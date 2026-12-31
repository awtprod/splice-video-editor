//! `.braw` clips on a timeline, through the engine the monitor and the export use, with the
//! stand-in library behind the real bridge: every picture shows its own number, so a frame early,
//! late, held or passed over is seen.
#![cfg(any(windows, target_os = "linux"))]

#[path = "../../splice-engine/tests/common/mod.rs"]
mod common;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::{Value, json};
use splice_braw_standin::{ClipFile, Fault, Release};
use splice_engine::encode::VideoCodec;
use splice_engine::plan::{SequenceId, Strictness};
use splice_engine::{Engine, EngineError, EngineOptions, ExportOptions, PlaybackSession, Shape, Walk};
use splice_model::Project;
use splice_raw::bridge::{Limits, pool};
use splice_render::Gpu;
use support::{inside, soon};

const W: u32 = 320;
const H: u32 = 180;

fn media(id: &str, path: &Path, more: Value) -> Value {
    let mut m = json!({"id": id, "name": path.file_name().unwrap().to_string_lossy(), "src": path.to_string_lossy(),
        "type": "video", "duration": 2, "raw": true, "fps": 24, "width": 640, "height": 360, "rawFormat": "braw"});
    m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    m
}

fn clip(id: &str, media: &str, start: f64, duration: f64, from: f64, more: Value) -> Value {
    let mut c = json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": duration,
        "in": from, "name": id});
    c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    c
}

fn project(media: Value, clips: Value) -> Project {
    let v = json!({"name": "p", "width": W, "height": H, "fps": 24, "media": media, "clips": clips});
    splice_model::migrate::open_any(&v.to_string()).unwrap().project
}

type Pixels = Vec<f32>;

fn number(px: &Pixels) -> Option<u64> {
    splice_braw_standin::read_number(W, H, |x, y| {
        let i = ((y * W + x) * 4) as usize;
        f64::from(px[i] + px[i + 1] + px[i + 2]) / 3.0
    })
}

struct Room<'a> {
    gpu: &'a Gpu,
    e: Engine,
}

impl Room<'_> {
    fn try_draw(&mut self, p: &Project, f: i64, strict: Strictness) -> Result<(Pixels, Vec<String>), String> {
        let (tex, _, r) = self.e.render_frame(self.gpu, p, f, W, H, strict).map_err(|e| e.to_string())?;
        let (_, _, px) = splice_render::read_texture(self.gpu, &tex).unwrap();
        Ok((px, r.notices.iter().map(|n| n.to_string()).collect()))
    }
    fn draw(&mut self, p: &Project, f: i64, strict: Strictness) -> Pixels {
        let (px, notices) = self.try_draw(p, f, strict).unwrap();
        assert!(notices.is_empty(), "{notices:?}");
        px
    }
    fn shown(&mut self, p: &Project, f: i64) -> Option<u64> {
        number(&self.draw(p, f, Strictness::Monitor))
    }
}

fn room(gpu: &Gpu) -> Room<'_> {
    Room { gpu, e: Engine::new(gpu, EngineOptions::default()) }
}

/// Two clips straight, one reversed, one at double speed, one inside a nest, one as a multicam
/// angle: what each timeline frame must show, by the rule every other footage follows.
fn everything(d: &Path) -> (Project, Vec<u64>) {
    let (media, clips, want) = parts(d);
    (project(media, clips), want)
}

fn parts(d: &Path) -> (Value, Value, Vec<u64>) {
    let (a, b) = (d.join("A001.braw"), d.join("B001.braw"));
    let odd = ClipFile { shuffle: true, slow_ms: 2, ..ClipFile::default() };
    odd.write(&a);
    ClipFile { frames: 60, ..odd }.write(&b);
    let ma = media("a", &a, json!({}));
    let mb = media("b", &b, json!({"duration": 2.5}));
    let child = json!({"name": "n", "width": W, "height": H, "fps": 24, "media": [ma.clone()],
        "clips": [clip("in", "a", 0.0, 0.5, 0.5, json!({}))]});
    let (media, clips) = (
        json!([
            ma, mb,
            {"id": "n", "name": "n", "src": "", "type": "video", "duration": 0.5, "nestedSequence": "s-n", "nestedProject": child},
            {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
             "multicam": {"angles": [{"mediaId": "a"}, {"mediaId": "b"}]}},
        ]),
        json!([
            clip("one", "a", 0.0, 0.5, 0.25, json!({})),
            clip("two", "b", 0.5, 0.5, 2.0, json!({})),
            clip("back", "a", 1.0, 0.5, 0.5, json!({"reverse": true})),
            clip("fast", "b", 1.5, 0.5, 0.0, json!({"speed": 2})),
            clip("nest", "n", 2.0, 0.5, 0.0, json!({})),
            clip("angle", "mc", 2.5, 0.5, 1.0, json!({"multicamAngle": 1})),
        ]),
    );
    let mut want: Vec<u64> = (6..18).collect();
    want.extend(48..60);
    want.extend((12..24).rev());
    want.extend((0..12).map(|n| n * 2));
    want.extend(12..24);
    want.extend(24..36);
    (media, clips, want)
}

#[test]
fn every_way_of_playing_shows_the_right_frame() {
    inside("every_way_of_playing_shows_the_right_frame", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let (p, want) = everything(d);
        let mut r = room(&gpu);
        // Played: the session's own look-ahead, opening each clip before its cut.
        let t = splice_render::Compositor::target(&gpu, W, H).unwrap();
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        for (f, w) in want.iter().enumerate() {
            let report = session.render(&mut r.e, &gpu, &p, p.frame_rate.frames(f as i64), &t).unwrap();
            assert!(report.notices.is_empty() && !report.repeated, "{:?}", report.notices);
            let (_, _, px) = splice_render::read_texture(&gpu, &t).unwrap();
            assert_eq!(number(&px), Some(*w), "played, frame {f}");
        }
        assert_eq!(pool().running().len(), 2, "one process a clip, however often it is on the timeline");
        // Played backwards, stepped backwards, and jumped about, each by an engine that has nothing.
        let mut r = room(&gpu);
        let mut session = PlaybackSession::new(SequenceId::Main, -1.0);
        for f in (0..want.len()).rev() {
            session.render(&mut r.e, &gpu, &p, p.frame_rate.frames(f as i64), &t).unwrap();
            let (_, _, px) = splice_render::read_texture(&gpu, &t).unwrap();
            assert_eq!(number(&px), Some(want[f]), "played backwards, frame {f}");
        }
        let mut r = room(&gpu);
        for f in (0..want.len()).rev() {
            assert_eq!(r.shown(&p, f as i64), Some(want[f]), "stepped backwards, frame {f}");
        }
        let mut r = room(&gpu);
        for k in 0..want.len() {
            let f = k * 31 % want.len();
            assert_eq!(r.shown(&p, f as i64), Some(want[f]), "jumped to frame {f}");
        }
    });
}

#[test]
fn the_exported_file_shows_what_the_monitor_does() {
    inside("the_exported_file_shows_what_the_monitor_does", Release::Five, |d| {
        let Some(gpu) = common::gpu() else { return };
        let (p, want) = everything(d);
        let mut r = room(&gpu);
        // Monitor (half size) and export (full) agree picture by picture but for that.
        for f in [0, 13, 30, 40, 55, 70] {
            let (m, x) = (r.draw(&p, f, Strictness::Monitor), r.draw(&p, f, Strictness::Export));
            assert_eq!((number(&m), number(&x)), (Some(want[f as usize]), Some(want[f as usize])));
            // Away from the edges between the stand-in's areas.
            for (x0, y0) in [(5, 90), (15, 90), (240, 10), (240, 30), (240, 50)] {
                let i = ((y0 * W + x0) * 4) as usize;
                for c in 0..3 {
                    assert!((m[i + c] - x[i + c]).abs() < 0.004, "frame {f} at {x0},{y0}: {} {}", m[i + c], x[i + c]);
                }
            }
        }
        // The export's picture is a whole one: a clip that gives no smaller ones is only exported.
        let f = d.join("whole.braw");
        ClipFile { refuses: vec!["smaller"], ..ClipFile::default() }.write(&f);
        let whole = project(json!([media("w", &f, json!({}))]), json!([clip("c", "w", 0.0, 2.0, 0.0, json!({}))]));
        assert_eq!(number(&r.draw(&whole, 3, Strictness::Export)), Some(3));
        let (_, notices) = r.try_draw(&whole, 3, Strictness::Monitor).unwrap();
        assert!(notices.iter().any(|n| n.contains("cannot be developed at this size")), "{notices:?}");

        let out = d.join("out.mov");
        let options = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
        let mut e = Engine::new(&gpu, EngineOptions::default());
        splice_engine::export(&mut e, &gpu, &p, &out, options).unwrap();
        let mut dec = splice_media::VideoDecoder::open(&out, &splice_media::VideoOptions::default()).unwrap();
        for (f, w) in want.iter().enumerate() {
            let v = dec.next_frame().unwrap().expect("a frame");
            let full = f64::from(1u32 << v.layout.components[0].depth);
            let got = splice_braw_standin::read_number(W, H, |x, y| f64::from(v.sample(0, x, y)) / full * 1.1 - 0.06);
            assert_eq!(got, Some(*w), "exported frame {f}");
        }
        assert!(dec.next_frame().unwrap().is_none());
    });
}

/// Middle grey (18 %) in Film Gen 5 is 38.4 % of the signal: read as log it is shown at BT.709's
/// middle grey, not as the flat picture the numbers are.
#[test]
fn log_looks_right_without_choosing_anything() {
    inside("log_looks_right_without_choosing_anything", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        // The stand-in's top band says the ISO as a number: 25155 of 65535 is 0.38384.
        let grey = d.join("grey.braw");
        ClipFile { iso: 25155, ..ClipFile::default() }.write(&grey);
        let mut r = room(&gpu);
        let mut top = |more: Value, clip_more: Value| -> f32 {
            let p = project(json!([media("a", &grey, more)]), json!([clip("c", "a", 0.0, 1.0, 0.0, clip_more)]));
            let (m, x) = (r.draw(&p, 3, Strictness::Monitor), r.draw(&p, 3, Strictness::Export));
            assert_eq!((number(&m), number(&x)), (Some(3), Some(3)));
            let i = ((10 * W + 240) * 4) as usize;
            assert!((m[i] - x[i]).abs() < 0.004);
            m[i]
        };
        let shown = top(json!({}), json!({}));
        // What a log file with that input colour set on it shows.
        let same = splice_render_grey();
        assert!((shown - same).abs() < 0.02, "{shown}, not {same}");
        // Chosen to be a finished picture: as it is.
        let finished = top(json!({}), json!({"rawSettings": {"colorSpace": "rec709", "gamma": "rec709"}}));
        assert!((finished - 0.3838).abs() < 0.002, "{finished}");
        // One of the library's own chosen, and how it is read: turned into the sequence's colours it is
        // as light as the number says (linear light), and as it is without.
        let turn = splice_model::camera_raw::TRANSFORM;
        let linear = json!({"rawSettings": {"colorSpace": "rec2020", "gamma": "linear", turn: true}});
        assert!((top(json!({}), linear.clone()) - 0.6153).abs() < 0.01, "BT.709's curve of 0.38384");
        let mut plain = linear;
        plain["rawSettings"][turn] = false.into();
        assert!((top(json!({}), plain) - 0.3838).abs() < 0.002);
        // Film Gen 5 left as it is, for a transform of the user's own; the clip counts before its file.
        let flat = top(json!({"rawDefaults": {turn: true}}), json!({"rawSettings": {turn: false}}));
        assert!((flat - 0.3838).abs() < 0.002, "{flat}");
        // An input colour of the user's own counts, whatever the settings are.
        let other = top(json!({"inputColor": {"space": "sony-slog3"}}), json!({}));
        assert!((other - shown).abs() > 0.02, "{other} {shown}");
        // With an input LUT the LUT gets the log picture itself.
        let lut = json!({"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]});
        let through = top(json!({"inputLut": lut}), json!({}));
        assert!((through - 0.3838).abs() < 0.004, "{through}");
    });
}

/// 18 % grey as Splice shows it: BT.709's curve or the display's, by the model it works in.
fn splice_render_grey() -> f32 {
    // 1.099 · 0.18^0.45 − 0.099
    0.409
}

#[test]
fn settings_of_the_clip_reach_the_picture_and_misses_are_named() {
    inside("settings_of_the_clip_reach_the_picture_and_misses_are_named", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let (a, b) = (d.join("a.braw"), d.join("b.braw"));
        ClipFile::default().write(&a);
        ClipFile { refuses: vec!["iso"], bends: vec!["gamma"], ..ClipFile::default() }.write(&b);
        let mut r = room(&gpu);
        let finished = json!({"decodeUsing": "clip", "colorSpace": "rec709", "gamma": "rec709"});
        let mut band = |path: &Path, settings: Value| {
            let mut s = finished.clone();
            s.as_object_mut().unwrap().extend(settings.as_object().unwrap().clone());
            let p = project(
                json!([media("m", path, json!({}))]),
                json!([clip("shot", "m", 0.0, 1.0, 0.0, json!({"rawSettings": s}))]),
            );
            let (px, notices) = r.try_draw(&p, 2, Strictness::Monitor).unwrap();
            assert_eq!(number(&px), Some(2));
            let (_, _, report) = r.e.render_frame(&gpu, &p, 2, W, H, Strictness::Monitor).unwrap();
            let refused = &report.raw_refused[0];
            assert_eq!((&*refused.0, refused.1.is_empty()), ("shot", notices.is_empty()), "{refused:?}");
            if !notices.is_empty() {
                assert_eq!(refused.1, ["iso", "gamma"]);
            }
            // Drawn again from the cache: the same words.
            assert_eq!(r.try_draw(&p, 2, Strictness::Monitor).unwrap().1, notices);
            ((px[((10 * W + 240) * 4) as usize] * 65535.0).round() as i64, notices)
        };
        for iso in [12000, 24000, 12800] {
            let (v, n) = band(&a, json!({"iso": iso}));
            assert!((v - iso).abs() < 70 && n.is_empty(), "ISO {iso}: {v} {n:?}");
        }
        let (_, n) = band(&b, json!({"iso": 800}));
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(n[0].contains("shot: Blackmagic's library can't apply ISO, gamma"), "{n:?}");
        // What a panel asks of the file.
        let p = project(json!([media("m", &a, json!({}))]), json!([]));
        let facts = splice_engine::camera_raw::facts(&p.media[0], &a, &Default::default()).unwrap();
        assert!(matches!(&facts.decoder, splice_engine::camera_raw::Decoder::Library(v) if !v.is_empty()), "{facts:?}");
        assert!(facts.off("iso").is_none() && facts.no_picker().is_some());

        // What Splice switches off in every clip stays on: said, and the picture is a log one all the same.
        let c = d.join("c.braw");
        ClipFile { iso: 25155, ..ClipFile::default() }.write(&a);
        ClipFile { iso: 25155, refuses: vec!["clipLut", "gamutCompression"], ..ClipFile::default() }.write(&c);
        let mut plain = |path: &Path| {
            let p = project(json!([media("m", path, json!({}))]), json!([clip("shot", "m", 0.0, 1.0, 0.0, json!({}))]));
            let (px, notices) = r.try_draw(&p, 2, Strictness::Monitor).unwrap();
            ((px[((10 * W + 240) * 4) as usize] * 65535.0).round() as i64, notices)
        };
        let (as_usual, still_on) = (plain(&a), plain(&c));
        assert_eq!((as_usual.0, as_usual.1.len(), still_on.1.len()), (still_on.0, 0, 2), "{still_on:?}");
        for what in ["the clip's own LUT", "the gamut compression"] {
            let says = format!("shot: Blackmagic's library does not switch off {what}");
            assert!(still_on.1.iter().any(|n| n.contains(&says)), "{still_on:?}");
        }
    });
}

#[test]
fn trouble_is_told_and_the_next_frame_plays_but_an_export_stops() {
    inside("trouble_is_told_and_the_next_frame_plays_but_an_export_stops", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        pool().set_limits(Limits {
            silence: Duration::from_secs(2),
            export_silence: Duration::from_secs(2),
            pause: Duration::ZERO,
            ..Limits::default()
        });
        let faults = [
            (4, Fault::Crash, "stopped working"),
            (8, Fault::Hang, "did not answer for 2 s"),
            (12, Fault::Size, "which is not this clip's"),
            // (The code that means a dropped frame when it is read means nothing of the kind later.)
            (16, Fault::Odd, "could not be developed"),
        ];
        let f = d.join("a.braw");
        ClipFile { faults: faults.iter().map(|x| (x.0, x.1)).collect(), ..ClipFile::default() }.write(&f);
        let m = media("a", &f, json!({}));
        let c = clip("c", "a", 0.0, 2.0, 0.0, json!({}));
        let flat = project(json!([m.clone()]), json!([c.clone()]));
        let child = json!({"name": "n", "width": W, "height": H, "fps": 24, "media": [m], "clips": [c]});
        let nested = project(
            json!([{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n", "nestedProject": child}]),
            json!([clip("o", "n", 0.0, 2.0, 0.0, json!({}))]),
        );
        for (kind, p) in [("flat", &flat), ("nested", &nested)] {
            let mut r = room(&gpu);
            for n in 0..20i64 {
                let (px, notices) = r.try_draw(p, n, Strictness::Monitor).unwrap();
                match faults.iter().find(|x| x.0 as i64 == n) {
                    Some((_, _, says)) => {
                        assert!(
                            notices.iter().any(|t| t.contains(says) && t.contains("a.braw")),
                            "{kind} {n}: {notices:?}"
                        );
                        assert_eq!(number(&px), Some(0), "the dark slate, not a picture");
                    }
                    None => assert_eq!((number(&px), notices.len()), (Some(n as u64), 0), "{kind} {n}: {notices:?}"),
                }
            }
            // An export never passes over one of them.
            for (at, _, says) in &faults {
                let mut r = room(&gpu);
                let e = r.try_draw(p, *at as i64, Strictness::Export).unwrap_err();
                assert!(e.contains(says), "{kind} {at}: {e}");
            }
        }
        // A nest drawn while the library was too slow is not kept: it is right when the library is.
        let mut r = room(&gpu);
        let usual = Limits { pause: Duration::ZERO, ..Limits::default() };
        assert_eq!(r.shown(&nested, 1), Some(1));
        pool().set_limits(Limits { silence: Duration::ZERO, ..usual });
        let (_, notices) = r.try_draw(&nested, 30, Strictness::Monitor).unwrap();
        assert!(notices.iter().any(|t| t.contains("did not answer")), "{notices:?}");
        pool().set_limits(usual);
        assert_eq!(r.shown(&nested, 30), Some(30));

        let out = d.join("out.mov");
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let options = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
        let says = splice_engine::export(&mut e, &gpu, &flat, &out, options).unwrap_err().to_string();
        assert!(says.contains("stopped working"), "{says}");
        assert!(!out.exists(), "no file is left that looks finished");
    });
}

/// One frame the camera dropped is no reason to stop an export: the frame before it stays (at the
/// start of a clip, the next one comes early), the sound where it is, and it is said.
#[test]
fn a_frame_the_camera_dropped_is_held_over_and_named() {
    inside("a_frame_the_camera_dropped_is_held_over_and_named", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let f = d.join("a.braw");
        let gone = [0u64, 1, 10, 11, 12, 20, 47];
        let want = |n: u64| match n {
            0 | 1 => 2,
            10..=12 => 9,
            20 => 19,
            47 => 46,
            n => n,
        };
        ClipFile { faults: gone.map(|n| (n, Fault::Dropped)).to_vec(), shuffle: true, ..ClipFile::default() }.write(&f);
        let m = media("a", &f, json!({}));
        let c = clip("c", "a", 0.0, 2.0, 0.0, json!({}));
        let flat = project(json!([m.clone()]), json!([c.clone()]));
        let back = project(json!([m.clone()]), json!([clip("c", "a", 0.0, 2.0, 0.0, json!({"reverse": true}))]));
        let child = json!({"name": "n", "width": W, "height": H, "fps": 24, "media": [m], "clips": [c]});
        let nested = project(
            json!([{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n", "nestedProject": child}]),
            json!([clip("o", "n", 0.0, 2.0, 0.0, json!({}))]),
        );
        for strict in [Strictness::Monitor, Strictness::Export] {
            for (kind, p) in [("flat", &flat), ("nested", &nested), ("back", &back)] {
                let mut r = room(&gpu);
                // Jumped about, and then all of it again, from what is kept.
                for k in (0..48u64).map(|k| k * 29 % 48).chain(0..48) {
                    let n = if kind == "back" { 47 - k } else { k };
                    let (px, notices) = r.try_draw(p, k as i64, strict).unwrap();
                    assert_eq!(number(&px), Some(want(n)), "{kind} {strict:?} {n}: {notices:?}");
                    let says = format!("the camera dropped frame {n}; frame {} is shown in its place", want(n));
                    match gone.contains(&n) {
                        true => assert!(notices.len() == 1 && notices[0].contains(&says), "{kind} {n}: {notices:?}"),
                        false => assert!(notices.is_empty(), "{kind} {n}: {notices:?}"),
                    }
                }
            }
        }
        // The exported file, and what its report says: each hole once.
        for (p, forwards) in [(&flat, true), (&back, false)] {
            let out = d.join("out.mov");
            let mut e = Engine::new(&gpu, EngineOptions::default());
            let options = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
            let report = splice_engine::export(&mut e, &gpu, p, &out, options).unwrap();
            let mut said: Vec<String> = report.notices.iter().map(|n| n.kind.text()).collect();
            said.sort();
            assert_eq!(
                said,
                [
                    "a.braw: the camera dropped frame 20; frame 19 is shown in its place",
                    "a.braw: the camera dropped frame 47; frame 46 is shown in its place",
                    "a.braw: the camera dropped frames 0 to 1; frame 2 is shown in their place",
                    "a.braw: the camera dropped frames 10 to 12; frame 9 is shown in their place",
                ]
            );
            let mut dec = splice_media::VideoDecoder::open(&out, &splice_media::VideoOptions::default()).unwrap();
            for f in 0..48u64 {
                let v = dec.next_frame().unwrap().expect("a frame");
                let full = f64::from(1u32 << v.layout.components[0].depth);
                let got =
                    splice_braw_standin::read_number(W, H, |x, y| f64::from(v.sample(0, x, y)) / full * 1.1 - 0.06);
                assert_eq!(got, Some(want(if forwards { f } else { 47 - f })), "exported frame {f}");
            }
        }
        // All of them gone: that is no picture.
        ClipFile { faults: (0..48).map(|n| (n, Fault::Dropped)).collect(), ..ClipFile::default() }.write(&f);
        let mut r = room(&gpu);
        let (px, notices) = r.try_draw(&flat, 5, Strictness::Monitor).unwrap();
        assert!(number(&px) == Some(0) && notices[0].contains("dropped every frame"), "{notices:?}");
        assert!(r.try_draw(&flat, 5, Strictness::Export).unwrap_err().contains("dropped every frame"));
    });
}

/// A proxy made by the library: every frame in its place, those the camera dropped held over, the
/// numbers read as the original's are; its process ends with it. A curve the library does not take
/// is not taken for one either.
#[test]
fn a_proxy_shows_what_the_library_would() {
    inside("a_proxy_shows_what_the_library_would", Release::Six, |d| {
        use splice_engine::raw_proxy::{self, StandIn, StandInOf};
        let Some(gpu) = common::gpu() else { return };
        let turn = splice_model::camera_raw::TRANSFORM;
        let gone = [0u64, 10, 11, 47];
        let want = |n: u64| match n {
            0 => 1,
            10 | 11 => 9,
            47 => 46,
            n => n,
        };
        let film = ClipFile { iso: 25155, slow_ms: 2, shuffle: true, ..ClipFile::default() };
        let cases = [
            ("film", film.clone(), json!({})),
            ("own", film.clone(), json!({"decodeUsing": "clip", "iso": 12800, "gamma": "bmd_film_gen5", turn: true})),
            (
                "refused",
                ClipFile { refuses: vec!["gamma"], ..film.clone() },
                json!({"gamma": "arri_logc3", turn: true}),
            ),
            ("holes", ClipFile { faults: gone.map(|n| (n, Fault::Dropped)).to_vec(), ..film }, json!({})),
        ];
        for (name, file, settings) in cases {
            let f = d.join(format!("{name}.braw"));
            file.write(&f);
            let p = project(
                json!([media("m", &f, json!({}))]),
                json!([clip("shot", "m", 0.0, 2.0, 0.0, json!({"rawSettings": settings}))]),
            );
            let (m, c) = (p.media.first().unwrap(), p.clips.first().unwrap());
            let s = splice_engine::camera_raw::effective(Some(c), m, splice_raw::RawFormat::Braw);
            let out = d.join(format!("{name}.mov"));
            pool().end_all();
            let before = pool().started();
            let done = raw_proxy::make(m, &f, &s, &out, 1, 2, Arc::default(), &mut |_, _| true);
            assert_eq!(done, Ok(true), "{name}");
            assert_eq!((pool().started() - before, pool().running()), (1, vec![]), "{name}: one process, and it ended");
            let find = move |_: &_, _| Some(StandIn { path: out.clone(), of: StandInOf::Same });
            let options = EngineOptions { raw_stand_ins: Some(Arc::new(find)), ..Default::default() };
            let mut monitor = Room { gpu: &gpu, e: Engine::new(&gpu, options) };
            let mut original = room(&gpu);
            for n in 0..48i64 {
                let (px, notices) = monitor.try_draw(&p, n, Strictness::Monitor).unwrap();
                assert!(notices.is_empty(), "{name} {n}: {notices:?}");
                let shows = if name == "holes" { want(n as u64) } else { n as u64 };
                assert_eq!(number(&px), Some(shows), "{name}, frame {n}");
                if n % 16 == 5 {
                    let (px2, _) = original.try_draw(&p, n, Strictness::Export).unwrap();
                    for y in [10, 30, 50, 70, 90, 110] {
                        let i = ((y * W + 240) * 4) as usize;
                        for k in i..i + 3 {
                            assert!((px[k] - px2[k]).abs() < 0.012, "{name} {n} at {y}: {} {}", px[k], px2[k]);
                        }
                    }
                }
            }
            assert!(
                monitor.e.render_frame(&gpu, &p, 3, W, H, Strictness::Monitor).unwrap().2.sources[0]
                    .1
                    .ends_with(".mov")
            );
        }
    });
}

/// A clip that is still being copied changes with every picture: that is not a process for each.
#[test]
fn a_clip_still_being_copied_is_not_opened_for_every_picture() {
    inside("a_clip_still_being_copied_is_not_opened_for_every_picture", Release::Six, |d| {
        use std::io::Write;
        let Some(gpu) = common::gpu() else { return };
        let f = d.join("a.braw");
        ClipFile { iso: 9000, ..ClipFile::default() }.write(&f);
        let finished = json!({"rawSettings": {"colorSpace": "rec709", "gamma": "rec709"}});
        let p = project(json!([media("a", &f, json!({}))]), json!([clip("c", "a", 0.0, 2.0, 0.0, finished)]));
        let mut r = room(&gpu);
        let mut seen = std::collections::HashSet::new();
        let mut told = 0;
        let begun = std::time::Instant::now();
        for n in 0..40i64 {
            // (Its text goes on being a clip.)
            std::fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"\n").unwrap();
            let (px, notices) = r.try_draw(&p, n, Strictness::Monitor).unwrap();
            assert_eq!(number(&px), Some(n as u64), "{notices:?}");
            told += usize::from(notices.iter().any(|n| n.contains("a.braw is still being written")));
            seen.extend(pool().running().iter().map(|r| r.0));
        }
        let most = 4 + 3 * (begun.elapsed().as_secs() / 5) as usize;
        assert!(seen.len() <= most && told >= 40 - most, "{} processes, told {told} times", seen.len());
        // An export takes the file as it is.
        ClipFile { iso: 20000, ..ClipFile::default() }.write(&f);
        let iso = |px: &Pixels| (px[((10 * W + 240) * 4) as usize] * 65535.0).round() as i64;
        let (px, notices) = r.try_draw(&p, 5, Strictness::Export).unwrap();
        assert!((iso(&px) - 20000).abs() < 70 && notices.is_empty(), "{} {notices:?}", iso(&px));
        // And once it is left alone the monitor does too, by itself.
        ClipFile { iso: 30000, ..ClipFile::default() }.write(&f);
        soon("the clip as it is now is shown", || {
            let (px, notices) = r.try_draw(&p, 6, Strictness::Monitor).unwrap();
            (iso(&px) - 30000).abs() < 70 && notices.is_empty()
        });
    });
}

/// So is one that cannot be read until it is whole; and a rest is counted from the last change, not
/// from the first.
#[test]
fn a_clip_that_cannot_be_read_yet_is_not_opened_for_every_picture_either() {
    inside("a_clip_that_cannot_be_read_yet_is_not_opened_for_every_picture_either", Release::Six, |d| {
        use std::io::Write;
        let Some(gpu) = common::gpu() else { return };
        pool().set_limits(Limits { pause: Duration::ZERO, ..Limits::default() });
        let whole = d.join("whole.braw");
        ClipFile::default().write(&whole);
        let whole = std::fs::read(whole).unwrap();
        for (name, begins) in [("never.braw", &whole[..40]), ("always.braw", &whole[..])] {
            let f = d.join(name);
            std::fs::write(&f, begins).unwrap();
            let p = project(json!([media("a", &f, json!({}))]), json!([clip("c", "a", 0.0, 2.0, 0.0, json!({}))]));
            let mut r = room(&gpu);
            let (before, begun) = (pool().started(), std::time::Instant::now());
            let mut drawn = 0;
            // (Longer where the machine draws slowly.)
            while begun.elapsed() < Duration::from_millis(3500) || drawn <= 20 {
                std::fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"\n").unwrap();
                let (px, notices) = r.try_draw(&p, drawn % 48, Strictness::Monitor).unwrap();
                let readable = name == "always.braw";
                assert!((number(&px) == Some(drawn as u64 % 48)) == readable || drawn % 48 == 0, "{notices:?}");
                assert!(readable || notices.iter().any(|n| n.contains("cannot open this clip")), "{notices:?}");
                drawn += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            // (Three in five seconds, the first one, and one more when it cannot be read: that is
            // looked at again by itself.)
            let opened = pool().started() - before;
            let most = 5 + 3 * (begun.elapsed().as_secs() / 5);
            assert!(opened <= most, "{name}: {drawn} pictures, {opened} openings");
            std::fs::write(&f, &whole).unwrap();
            soon("the whole clip is shown", || {
                let (px, notices) = r.try_draw(&p, 6, Strictness::Monitor).unwrap();
                number(&px) == Some(6) && notices.is_empty()
            });
        }
    });
}

/// With its noise reduced (within each frame: a RAW clip's is not measured) every frame is still its
/// own, on the monitor, in a nest and in an export: also the one that stands for a dropped one, and
/// after another clip took the file's place; and one without a picture comes back.
#[test]
fn a_clip_with_less_noise_shows_its_own_frames() {
    inside("a_clip_with_less_noise_shows_its_own_frames", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        pool().set_limits(Limits { pause: Duration::ZERO, ..Limits::default() });
        let f = d.join("a.braw");
        let holes = |gone: &[u64]| ClipFile {
            faults: gone.iter().map(|n| (*n, Fault::Dropped)).collect(),
            ..ClipFile::default()
        };
        let m = media("a", &f, json!({}));
        let c = |more: Value| clip("c", "a", 0.0, 2.0, 0.0, more);
        let less = json!({"denoise": {"luma": 100, "color": 100}});
        let flat = project(json!([m.clone()]), json!([c(less.clone())]));
        let child = json!({"name": "n", "width": W, "height": H, "fps": 24, "media": [m], "clips": [c(less)]});
        let nested = project(
            json!([{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n", "nestedProject": child}]),
            json!([clip("o", "n", 0.0, 2.0, 0.0, json!({}))]),
        );
        assert!(flat.clips.get(0).unwrap().denoise.is_some());
        for (kind, p) in [("flat", &flat), ("nested", &nested)] {
            for (reduce, strict) in [(0, Strictness::Monitor), (1, Strictness::Monitor), (0, Strictness::Export)] {
                let mut r = room(&gpu);
                r.e.set_reduce(reduce);
                for (gone, stands) in [(5u64, 4u64), (9, 8)] {
                    holes(&[gone]).write(&f);
                    for n in [4u64, 5, 6, 8, 9, 10, 5, 9] {
                        let (px, notices) = r.try_draw(p, n as i64, strict).unwrap();
                        let want = if n == gone { stands } else { n };
                        assert_eq!(number(&px), Some(want), "{kind} {reduce} {strict:?} {n}: {notices:?}");
                        assert_eq!(notices.len(), usize::from(n == gone), "{notices:?}");
                    }
                }
                assert_ne!(r.e.denoise_held(), (0, 0), "its noise is reduced");
            }
            let mut r = room(&gpu);
            ClipFile { open: "fail", ..ClipFile::default() }.write(&f);
            let (px, notices) = r.try_draw(p, 7, Strictness::Monitor).unwrap();
            assert!(number(&px) == Some(0) && notices.iter().any(|n| n.contains("cannot open")), "{notices:?}");
            holes(&[]).write(&f);
            soon("it is back", || {
                let (px, notices) = r.try_draw(p, 7, Strictness::Monitor).unwrap();
                number(&px) == Some(7) && notices.is_empty()
            });
        }
    });
}

/// However many frames in a row the camera dropped, the first try finds the one before them.
#[test]
fn a_long_hole_is_looked_through_at_once() {
    inside("a_long_hole_is_looked_through_at_once", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let f = d.join("a.braw");
        ClipFile { frames: 1500, faults: (3..1400).map(|n| (n, Fault::Dropped)).collect(), ..ClipFile::default() }
            .write(&f);
        let m = media("a", &f, json!({"duration": 62.5}));
        let p = project(json!([m]), json!([clip("c", "a", 0.0, 62.5, 0.0, json!({}))]));
        for strict in [Strictness::Monitor, Strictness::Export] {
            let (px, notices) = room(&gpu).try_draw(&p, 1390, strict).unwrap();
            assert_eq!(number(&px), Some(2), "{notices:?}");
            assert!(notices.len() == 1 && notices[0].contains("dropped frame 1390; frame 2 is shown"), "{notices:?}");
        }
    });
}

/// What the camera dropped is of one file: another one under the same name has its own holes. And
/// holes before and after the frame that stands for them are not one range.
#[test]
fn holes_are_of_one_file_and_told_as_they_are() {
    inside("holes_are_of_one_file_and_told_as_they_are", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let f = d.join("a.braw");
        let holes = |gone: &[u64]| ClipFile {
            frames: 24,
            faults: gone.iter().map(|n| (*n, Fault::Dropped)).collect(),
            ..ClipFile::default()
        };
        holes(&[0, 1, 3, 4]).write(&f);
        let m = media("a", &f, json!({"duration": 1}));
        let p = project(json!([m]), json!([clip("c", "a", 0.0, 1.0, 0.0, json!({}))]));
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let export = |e: &mut Engine| {
            let options = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
            let r = splice_engine::export(e, &gpu, &p, &d.join("out.mov"), options).unwrap();
            let mut said: Vec<String> = r.notices.iter().map(|n| n.kind.text()).collect();
            said.sort();
            said
        };
        assert_eq!(
            export(&mut e),
            [
                "a.braw: the camera dropped frames 0 to 1; frame 2 is shown in their place",
                "a.braw: the camera dropped frames 3 to 4; frame 2 is shown in their place",
            ]
        );
        holes(&[7]).write(&f);
        assert_eq!(export(&mut e), ["a.braw: the camera dropped frame 7; frame 6 is shown in its place"]);
        let mut r = Room { gpu: &gpu, e };
        for n in [0, 1, 3, 4, 23] {
            assert_eq!(r.shown(&p, n), Some(n as u64));
        }
    });
}

#[test]
fn a_clip_put_right_or_taken_away_is_noticed() {
    inside("a_clip_put_right_or_taken_away_is_noticed", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        pool().set_limits(Limits { pause: Duration::ZERO, ..Limits::default() });
        let f = d.join("a.braw");
        ClipFile::default().write(&f);
        let finished = json!({"rawSettings": {"colorSpace": "rec709", "gamma": "rec709"}});
        let p = project(json!([media("a", &f, json!({}))]), json!([clip("c", "a", 0.0, 2.0, 0.0, finished)]));
        let mut r = room(&gpu);
        let iso = |r: &mut Room| {
            let px = r.draw(&p, 5, Strictness::Monitor);
            assert_eq!(number(&px), Some(5));
            (px[((10 * W + 240) * 4) as usize] * 65535.0).round() as i64
        };
        assert!((iso(&mut r) - 400).abs() < 70);
        // Settings written beside the clip while Splice runs, changed, and removed.
        let side = d.join("a.sidecar");
        for v in [20000, 30000] {
            std::fs::write(&side, format!("{{\"iso\": {v}}}")).unwrap();
            let got = iso(&mut r);
            assert!((got - v).abs() < 70, "{got}, not {v}");
        }
        std::fs::remove_file(&side).unwrap();
        assert!((iso(&mut r) - 400).abs() < 70);
        // Another clip under the same name.
        ClipFile { iso: 9000, ..ClipFile::default() }.write(&f);
        assert!((iso(&mut r) - 9000).abs() < 70);
        soon("one process, of the clip as it is now", || pool().running().len() == 1);
        // Gone: words, and no picture of it.
        std::fs::remove_file(&f).unwrap();
        let mut r2 = room(&gpu);
        for (r, f) in [(&mut r, 6), (&mut r2, 5)] {
            match r.try_draw(&p, f, Strictness::Monitor) {
                Ok((px, notices)) => assert!(!notices.is_empty() && number(&px) != Some(f as u64), "{notices:?}"),
                Err(e) => assert!(e.contains("a.braw"), "{e}"),
            }
            assert!(r.try_draw(&p, f, Strictness::Export).is_err());
        }
    });
}

#[test]
fn a_library_taken_away_while_splice_runs_is_told() {
    inside("a_library_taken_away_while_splice_runs_is_told", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        pool().set_limits(Limits { pause: Duration::ZERO, ..Limits::default() });
        let library = std::path::PathBuf::from(std::env::var_os("SPLICE_BRAW_SDK").unwrap());
        let f = d.join("a.braw");
        ClipFile::default().write(&f);
        let p = project(json!([media("a", &f, json!({}))]), json!([clip("c", "a", 0.0, 2.0, 0.0, json!({}))]));
        let mut r = room(&gpu);
        assert_eq!(r.shown(&p, 1), Some(1));
        pool().end_all();
        // (Windows lets go of the file when the last process with it is gone.)
        let kept = library.with_extension("kept");
        soon("the library can be moved", || std::fs::rename(&library, &kept).is_ok());
        let (px, notices) = r.try_draw(&p, 9, Strictness::Monitor).unwrap();
        assert!(number(&px) == Some(0) && notices.iter().any(|n| n.contains("cannot be loaded")), "{notices:?}");
        // Not found at all, by an engine that starts now; then installed while it runs.
        let mut r = room(&gpu);
        let (_, notices) = r.try_draw(&p, 9, Strictness::Monitor).unwrap();
        assert!(notices.iter().any(|n| n.contains("Install Blackmagic RAW, free from")), "{notices:?}");
        let e = r.try_draw(&p, 9, Strictness::Export).unwrap_err();
        assert!(e.contains("has no picture. Install Blackmagic RAW, free from"), "{e}");
        std::fs::rename(&kept, &library).unwrap();
        soon("the picture comes back by itself", || {
            r.try_draw(&p, 9, Strictness::Monitor).is_ok_and(|(px, _)| number(&px) == Some(9))
        });
        // Another one chosen in File > RAW decoders…: it counts from the next picture on, and so
        // does forgetting it.
        let other = splice_braw_standin::install(&d.join("other"), Release::Two);
        splice_raw::vendor::save_decoder_path("braw", other.to_str().unwrap()).unwrap();
        let (px, notices) = r.try_draw(&p, 12, Strictness::Monitor).unwrap();
        assert!(number(&px) == Some(0) && notices.iter().any(|n| n.contains("before version 3.0")), "{notices:?}");
        splice_raw::vendor::save_decoder_path("braw", "").unwrap();
        assert_eq!(r.shown(&p, 12), Some(12));
    });
}

#[test]
fn a_cancelled_export_stops_at_once() {
    inside("a_cancelled_export_stops_at_once", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let f = d.join("a.braw");
        ClipFile { faults: vec![(3, Fault::Hang)], ..ClipFile::default() }.write(&f);
        let p = project(json!([media("a", &f, json!({}))]), json!([clip("c", "a", 0.0, 2.0, 0.0, json!({}))]));
        let stop = Arc::new(AtomicBool::new(false));
        let mut options = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
        options.cancel = Some(stop.clone());
        let flag = std::thread::spawn(move || {
            soon("the clip is being read", || !pool().running().is_empty());
            std::thread::sleep(Duration::from_millis(500));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            std::time::Instant::now()
        });
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let r = splice_engine::export(&mut e, &gpu, &p, &d.join("out.mov"), options);
        let waited = flag.join().unwrap().elapsed();
        assert!(matches!(r, Err(splice_engine::EngineError::Cancelled)), "{r:?}");
        assert!(waited < Duration::from_secs(5), "{waited:?}");
    });
}

/// A project of every way of playing, with clips graded, read as finished pictures, put through a
/// look and with their noise reduced; the files are told ahead as the import tells them, or not at all.
fn for_a_monitor(d: &Path) -> (splice_model::ValidProject, Vec<u64>, [std::path::PathBuf; 2]) {
    let (mut files, mut clips, mut want) = parts(d);
    // (Inside the nest too, where it is the first to need its shaders.)
    files[2]["nestedProject"]["clips"][0]["color"] = json!({"exposure": 0.1});
    let lut = json!({"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]});
    let c = d.join("A001.braw");
    files.as_array_mut().unwrap().push(media("look", &c, json!({"inputLut": lut})));
    clips.as_array_mut().unwrap().extend([
        clip("graded", "a", 3.0, 0.25, 0.0, json!({"color": {"exposure": 0.1}})),
        clip(
            "finished",
            "a",
            3.25,
            0.25,
            0.0,
            json!({"rawSettings": {"colorSpace": "rec709", "gamma": "rec709", "debayer": "quarter"}}),
        ),
        clip("look", "look", 3.5, 0.25, 0.0, json!({})),
        clip("less noise", "a", 3.75, 0.25, 0.0, json!({"denoise": {}})),
    ]);
    want.extend((0..4).flat_map(|_| 0..6));
    (splice_model::ValidProject::check(project(files, clips)).unwrap(), want, [c, d.join("B001.braw")])
}

#[test]
fn a_monitor_that_was_told_of_the_clips_never_waits_for_a_shader() {
    inside("a_monitor_that_was_told_of_the_clips_never_waits_for_a_shader", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        let (p, want, files) = for_a_monitor(d);
        let mut e = Engine::new(&gpu, EngineOptions::default());
        e.set_waits(false);
        for f in &files {
            let told = splice_raw::probe::probe(f, None).unwrap();
            e.know(f, Shape::of_braw((told.width.unwrap(), told.height.unwrap())).unwrap());
        }
        let mut walk = Walk::default();
        for reduce in [0, 1] {
            let (w, h) = (W >> reduce, H >> reduce);
            let into = splice_render::Compositor::target(&gpu, w, h).unwrap();
            e.set_reduce(reduce);
            walk.follow(&p, splice_model::Time::ZERO, ((w, h), reduce));
            while walk.step(&mut e, &gpu) {}
            soon("the shaders are made", || gpu.pipelines().1 == 0);
            let made = gpu.pipelines().0;
            for (n, want) in want.iter().enumerate() {
                let drawn = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(n as i64), &into);
                assert!(
                    drawn.as_ref().is_ok_and(|r| r.notices.is_empty()),
                    "frame {n} at 1/{}: {drawn:?}",
                    1 << reduce
                );
                if reduce == 0 {
                    assert_eq!(number(&splice_render::read_texture(&gpu, &into).unwrap().2), Some(*want), "frame {n}");
                }
            }
            assert_eq!(gpu.pipelines().0, made, "drawing at 1/{} made more", 1 << reduce);
        }
    });
}

#[test]
fn a_monitor_that_waits_for_a_shader_shows_the_right_frame_after() {
    inside("a_monitor_that_waits_for_a_shader_shows_the_right_frame_after", Release::Five, |d| {
        let Some(gpu) = common::gpu() else { return };
        let (p, want, _) = for_a_monitor(d);
        let mut e = Engine::new(&gpu, EngineOptions::default());
        e.set_waits(false);
        let into = splice_render::Compositor::target(&gpu, W, H).unwrap();
        let mut waited = 0;
        for (n, want) in want.iter().enumerate() {
            let at = p.frame_rate.frames(n as i64);
            loop {
                match e.render(&gpu, &p, &SequenceId::Main, at, &into) {
                    Err(EngineError::Preparing) => waited += 1,
                    r => {
                        assert!(r.as_ref().is_ok_and(|r| r.notices.is_empty()), "frame {n}: {r:?}");
                        break;
                    }
                }
                soon("it can go on", || e.can_go_on(&gpu));
            }
            // (Nothing half made is kept either: a nest is drawn once more from what was kept.)
            for again in [false, true] {
                if again {
                    e.render(&gpu, &p, &SequenceId::Main, at, &into).unwrap();
                }
                let got = number(&splice_render::read_texture(&gpu, &into).unwrap().2);
                assert_eq!(got, Some(*want), "frame {n}, again: {again}");
            }
        }
        assert!(waited > 0, "nothing had to be made: the test tests nothing");
    });
}
