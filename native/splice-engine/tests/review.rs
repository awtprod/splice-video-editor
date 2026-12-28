//! Regression tests from the review of the first engine change: exports never damage what is
//! at their destination, can be cancelled, read each media item's colour interpretation, carry
//! timecode across midnight, report a subclip's parent features, check only the footage a range
//! uses, keep their caches bounded, restore the background setting, and let playback wait only
//! for the frame being shown.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use splice_engine::plan::{Strictness, plan_frame};
use splice_engine::{Engine, EngineError, EngineOptions, ExportControl, ExportOptions, NoticeKind};
use splice_media::encode::VideoCodec;
use splice_model::Project;
use splice_render::Gpu;
use splice_testmedia as tm;

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// An untagged picture of fixed 8-bit Y'CbCr codes, 4:4:4.
fn codes(dir: &Path, name: &str, w: u32, h: u32, y: u8, cb: u8, cr: u8) -> PathBuf {
    let path = dir.join(name);
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=black:s={w}x{h}:r=24:d=3,format=yuv444p,geq=lum={y}:cb={cb}:cr={cr}"),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv444p",
        &s(&path),
    ]);
    path
}

fn signal(engine: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, x: u32, y: u32) -> [f32; 3] {
    let (tex, _, _) = engine.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
    let (w, _, px) = splice_render::read_texture(gpu, &tex).expect("read back");
    let i = ((y * w + x) * 4) as usize;
    let a = px[i + 3].max(1e-6);
    [px[i] / a, px[i + 1] / a, px[i + 2] / a]
}

/// R'G'B' of limited-range 8-bit codes with the matrix (Kr, Kb).
fn rgb(y: f64, cb: f64, cr: f64, kr: f64, kb: f64) -> [f64; 3] {
    let (y, cb, cr) = ((y - 16.0) / 219.0, (cb - 128.0) / 224.0, (cr - 128.0) / 224.0);
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
}

fn simple(src: &Path, seconds: f64) -> Value {
    json!({
        "name": "review", "width": 64, "height": 36, "fps": 24,
        "media": [{"id": "a", "name": "a", "src": s(src), "type": "video", "duration": 3}],
        "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": seconds, "in": 0}]
    })
}

fn no_partials(dir: &Path) {
    let left: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("splice-partial"))
        .collect();
    assert!(left.is_empty(), "partial files left behind: {left:?}");
}

#[test]
fn a_failed_or_cancelled_export_leaves_the_destination_untouched() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-atomic");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let p = project(simple(&src, 2.0));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let sentinel = b"an earlier delivery";
    // An encoder that cannot open (a VAAPI device that is not one): refused, nothing touched.
    let out = dir.join("out.mp4");
    std::fs::write(&out, sentinel).unwrap();
    let mut o = ExportOptions::picture(VideoCodec::parse("h264_vaapi").unwrap());
    o.hw_device = Some("/dev/null".into());
    assert!(splice_engine::export(&mut e, &gpu, &p, &out, o).is_err());
    assert_eq!(std::fs::read(&out).unwrap(), sentinel, "a failed export replaced the destination");
    no_partials(&dir);
    // Cancelled from the progress callback after two frames.
    let out = dir.join("out.mov");
    std::fs::write(&out, sentinel).unwrap();
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
    o.progress = Some(Box::new(|done, _| if done >= 2 { ExportControl::Stop } else { ExportControl::Continue }));
    assert!(matches!(splice_engine::export(&mut e, &gpu, &p, &out, o), Err(EngineError::Cancelled)));
    assert_eq!(std::fs::read(&out).unwrap(), sentinel, "a cancelled export replaced the destination");
    no_partials(&dir);
    // Cancelled through the flag before it starts: nothing is created.
    let fresh = dir.join("fresh.mov");
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
    o.cancel = Some(Arc::new(AtomicBool::new(true)));
    assert!(matches!(splice_engine::export(&mut e, &gpu, &p, &fresh, o), Err(EngineError::Cancelled)));
    assert!(!fresh.exists());
    no_partials(&dir);
    // A finished export replaces it.
    let o = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
    let report = splice_engine::export(&mut e, &gpu, &p, &out, o).expect("export");
    assert_eq!(report.frames, 48);
    assert_ne!(std::fs::read(&out).unwrap(), sentinel);
    no_partials(&dir);
}

#[test]
fn an_export_asked_for_sound_without_any_is_refused_not_silent() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-no-sound");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let p = project(simple(&src, 0.5));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let out = dir.join("out.mov");
    let o = ExportOptions::new(VideoCodec::parse("prores_hq").unwrap());
    let refusal = splice_engine::export(&mut e, &gpu, &p, &out, o).expect_err("no mix supplied").to_string();
    assert!(refusal.contains("asked for sound"), "{refusal}");
    assert!(!out.exists());
    no_partials(&dir);
}

#[test]
fn a_cancel_up_to_the_last_frame_still_leaves_the_destination_untouched() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-late-cancel");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let p = project(simple(&src, 0.5));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let sentinel = b"an earlier delivery";
    // The flag is set from the progress callback after the next-to-last and after the very last
    // frame: both before the file is published, so both must leave the destination alone.
    for late in [1u64, 0] {
        let out = dir.join("out.mov");
        std::fs::write(&out, sentinel).unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let set = flag.clone();
        let mut o = ExportOptions::picture(VideoCodec::parse("prores_hq").unwrap());
        o.cancel = Some(flag);
        o.progress = Some(Box::new(move |done, total| {
            if done + late >= total {
                set.store(true, std::sync::atomic::Ordering::Release);
            }
            ExportControl::Continue
        }));
        let r = splice_engine::export(&mut e, &gpu, &p, &out, o);
        assert!(matches!(r, Err(EngineError::Cancelled)), "cancelled {late} frame(s) before the end: {r:?}");
        assert_eq!(std::fs::read(&out).unwrap(), sentinel, "a late cancel replaced the destination");
        no_partials(&dir);
    }
}

#[test]
fn each_media_item_reads_its_untagged_source_with_its_own_matrix() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-matrix");
    // 1280×720 and untagged: the engine's own guess would be BT.709.
    let src = codes(&dir, "u.mkv", 1280, 720, 100, 160, 90);
    let p = project(json!({
        "name": "matrix", "width": 320, "height": 180, "fps": 24,
        "media": [
            {"id": "m601", "name": "a", "src": s(&src), "type": "video", "duration": 3, "colorMatrix": "bt601"},
            {"id": "m709", "name": "b", "src": s(&src), "type": "video", "duration": 3, "colorMatrix": "bt709"},
            {"id": "plain", "name": "c", "src": s(&src), "type": "video", "duration": 3}
        ],
        "clips": [
            {"id": "a", "mediaId": "m601", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
            {"id": "b", "mediaId": "m709", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0},
            {"id": "c", "mediaId": "plain", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 0}
        ]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let check = |got: [f32; 3], want: [f64; 3], what: &str| {
        for k in 0..3 {
            assert!((got[k] as f64 - want[k]).abs() < 1.0 / 255.0, "{what}: {got:?} vs {want:?}");
        }
    };
    let bt601 = rgb(100.0, 160.0, 90.0, 0.299, 0.114);
    let bt709 = rgb(100.0, 160.0, 90.0, 0.2126, 0.0722);
    // The same file, decoded once, read two ways (and back again from the GPU cache).
    for _ in 0..2 {
        check(signal(&mut e, &gpu, &p, 0, 160, 90), bt601, "colorMatrix bt601");
        check(signal(&mut e, &gpu, &p, 24, 160, 90), bt709, "colorMatrix bt709");
        check(signal(&mut e, &gpu, &p, 48, 160, 90), bt709, "no colorMatrix: the 720-line guess");
    }
    // A tag wins over the media item's setting, as in the reference.
    // Tagged in the bitstream (lossless H.264 with a VUI matrix).
    if !tm::has_encoder("libx264") {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "the test ffmpeg lacks libx264");
        return;
    }
    let tagged = dir.join("t.mp4");
    // The same codes, labelled BT.709 on the frames (setparams), so nothing converts them.
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=1280x720:r=24:d=3,format=yuv444p,geq=lum=100:cb=160:cr=90,setparams=colorspace=bt709:range=tv",
        "-c:v",
        "libx264",
        "-qp",
        "0",
        "-pix_fmt",
        "yuv444p",
        "-colorspace",
        "bt709",
        &s(&tagged),
    ]);
    let mut t = simple(&tagged, 1.0);
    t["width"] = json!(320);
    t["height"] = json!(180);
    t["media"][0]["colorMatrix"] = json!("bt601");
    let p = project(t);
    check(signal(&mut e, &gpu, &p, 0, 160, 90), bt709, "tagged BT.709 with colorMatrix bt601");
}

#[test]
fn start_timecode_wraps_at_midnight_at_every_broadcast_rate() {
    use splice_model::timecode::{format_smpte, parse_smpte};
    for (fps, drop, last) in [
        (24.0, false, "23:59:59:23"),
        (25.0, false, "23:59:59:24"),
        (29.97, true, "23:59:59;29"),
        (30.0, false, "23:59:59:29"),
        (50.0, false, "23:59:59:49"),
        (59.94, true, "23:59:59;59"),
        (60.0, false, "23:59:59:59"),
    ] {
        let mut v =
            json!({"name": "tc", "width": 64, "height": 36, "fps": fps, "media": [], "clips": [], "dropFrame": drop});
        let rate = project(v.clone()).frame_rate;
        v["startTimecode"] = json!(parse_smpte(last, rate, Some(drop)).unwrap());
        let p = project(v);
        assert_eq!(splice_engine::export::start_timecode(&p, 0).unwrap(), last, "{fps}");
        let midnight = if drop { "00:00:00;00" } else { "00:00:00:00" };
        assert_eq!(splice_engine::export::start_timecode(&p, 1).unwrap(), midnight, "{fps}: one frame later");
        let _ = format_smpte;
    }
}

#[test]
fn an_export_starting_after_midnight_carries_its_timecode() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-midnight");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let mut v = simple(&src, 1.0);
    v["fps"] = json!(60);
    v["startTimecode"] = json!(24 * 3600 * 60 - 1);
    let p = project(v);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let out = dir.join("tc.mov");
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
    o.range = Some((p.frame_rate.frames(1), p.frame_rate.frames(4)));
    let report = splice_engine::export(&mut e, &gpu, &p, &out, o).expect("export");
    assert_eq!(report.timecode.as_deref(), Some("00:00:00:00"));
    let probe = tm::ffprobe_json(&["-show_streams", &s(&out)]);
    assert!(probe.contains("\"timecode\": \"00:00:00:00\""), "{probe}");
    // Without a timecode track the report has no label either.
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
    o.timecode = false;
    let report = splice_engine::export(&mut e, &gpu, &p, &dir.join("none.mov"), o).expect("export");
    assert_eq!(report.timecode, None);
}

#[test]
fn a_subclip_of_a_raw_root_with_an_input_lut_plans_its_root_without_notices() {
    // Camera RAW and input {"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]}s both render now (phase 3d and colour): a subclip reading such
    // a root draws the root's source, and nothing is reported as not rendered.
    let dir = tm::scratch("review-subclip");
    let src = dir.join("a.dng");
    let v = json!({
        "name": "sub", "width": 64, "height": 36, "fps": 24,
        "media": [
            {"id": "root", "name": "root", "src": s(&src), "type": "video", "duration": 3, "raw": true,
             "inputLut": {"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]}},
            {"id": "child", "name": "child", "src": "", "type": "video", "duration": 1,
             "parentMediaId": "root", "subclipIn": 0.5, "subclipOut": 1.5}
        ],
        "clips": [{"id": "c", "mediaId": "child", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0}]
    });
    let p = project(v);
    let plan = plan_frame(&p, 0, Strictness::Monitor).unwrap();
    assert!(!plan.notices.iter().any(|n| matches!(n.kind, NoticeKind::NotRenderedYet(_))), "{:?}", plan.notices);
    assert!(
        plan.layers().any(
            |l| matches!(&l.content, splice_engine::plan::Content::Video { media, .. } if media.as_str() == "root")
        ),
        "the root's source is drawn"
    );
}

#[test]
fn a_broken_file_outside_the_range_does_not_stop_the_export() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-corrupt");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let broken = dir.join("broken.mov");
    std::fs::write(&broken, b"not a movie").unwrap();
    let mut v = simple(&src, 1.0);
    v["media"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "b", "name": "b", "src": s(&broken), "type": "video", "duration": 3}));
    v["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "later", "mediaId": "b", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 0}));
    let p = project(v);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
    o.range = Some((p.frame_rate.frames(0), p.frame_rate.frames(5)));
    let report =
        splice_engine::export(&mut e, &gpu, &p, &dir.join("ok.mov"), o).expect("a range that does not use the file");
    assert_eq!(report.frames, 5);
    // The whole sequence does use it.
    let o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
    assert!(splice_engine::export(&mut e, &gpu, &p, &dir.join("all.mov"), o).is_err());
}

#[test]
fn caches_are_bounded_released_and_the_background_is_restored() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-caches");
    let n = splice_engine::MAX_OPEN_SOURCES + 4;
    let mut media = Vec::new();
    let mut clips = Vec::new();
    for i in 0..n {
        let src = codes(&dir, &format!("s{i}.mkv"), 32, 18, 40 + i as u8, 128, 128);
        media.push(
            json!({"id": format!("m{i}"), "name": format!("m{i}"), "src": s(&src), "type": "video", "duration": 3}),
        );
        clips.push(json!({"id": format!("c{i}"), "mediaId": format!("m{i}"), "type": "video", "track": 1,
                          "start": i as f64 / 24.0, "duration": 1.0 / 24.0, "in": 0}));
    }
    let p = project(json!({"name": "many", "width": 64, "height": 36, "fps": 24, "media": media, "clips": clips}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (i, size) in [(64, 36), (32, 18), (128, 72), (64, 36)].iter().enumerate() {
        e.render_frame(&gpu, &p, i as i64, size.0, size.1, Strictness::Monitor).unwrap();
    }
    for f in 0..n as i64 {
        e.render_frame(&gpu, &p, f, 64, 36, Strictness::Monitor).unwrap();
    }
    let (sources, sizes) = e.held();
    assert!(sources <= splice_engine::MAX_OPEN_SOURCES, "{sources} sources held");
    assert!(sizes <= splice_engine::MAX_TARGET_SIZES, "{sizes} target sizes held");
    e.release();
    assert_eq!(e.held(), (0, 0));
    // An alpha export that fails part way restores the background; one that succeeds keeps a
    // transparent background that was already set.
    let out = dir.join("alpha.mov");
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_4444").unwrap());
    o.alpha = true;
    o.progress = Some(Box::new(|done, _| if done >= 1 { ExportControl::Stop } else { ExportControl::Continue }));
    assert!(splice_engine::export(&mut e, &gpu, &p, &out, o).is_err());
    assert!(!e.transparent_background(), "the failed alpha export left the background transparent");
    e.set_transparent_background(true);
    let o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
    splice_engine::export(&mut e, &gpu, &p, &dir.join("plain.mov"), o).unwrap();
    assert!(e.transparent_background(), "an export reset a background setting it did not own");
}

#[test]
fn render_reports_its_layers() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-layers");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let p = project(simple(&src, 1.0));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (_, _, report) = e.render_frame(&gpu, &p, 0, 64, 36, Strictness::Monitor).unwrap();
    assert_eq!(report.layers, 1);
    assert_eq!(report.sources.len(), 1);
}

#[test]
fn playback_waits_only_for_the_frame_on_screen() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-playback");
    let a = codes(&dir, "a.mkv", 64, 36, 60, 128, 128);
    let b = codes(&dir, "b.mkv", 64, 36, 200, 128, 128);
    let p = project(json!({
        "name": "two", "width": 64, "height": 36, "fps": 24,
        "media": [{"id": "a", "name": "a", "src": s(&a), "type": "video", "duration": 3},
                  {"id": "b", "name": "b", "src": s(&b), "type": "video", "duration": 3}],
        "clips": [{"id": "x", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                  {"id": "y", "mediaId": "b", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let target = splice_render::Compositor::target(&gpu, 64, 36).unwrap();
    let mut session = splice_engine::PlaybackSession::new(splice_engine::SequenceId::Main, 1.0);
    // At 0.5 s the clip at 1 s is prepared (look-ahead), but only the frame shown is taken.
    session.render(&mut e, &gpu, &p, p.frame_rate.frames(12), &target).unwrap();
    let st = session.stats();
    assert_eq!(st.ready + st.missed, 1, "{st:?}: a look-ahead source was waited for");
    assert_eq!(st.restarts, 2, "{st:?}: both sources are being decoded ahead");
}

#[test]
fn a_broken_one_frame_clip_that_ended_before_the_range_does_not_stop_the_export() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-corrupt-before");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let broken = dir.join("broken.mov");
    std::fs::write(&broken, b"not a movie").unwrap();
    // 25 fps: a one-frame broken clip at 0, a good clip from 0.2 s, no transitions.
    let p = project(json!({
        "name": "early", "width": 64, "height": 36, "fps": 25,
        "media": [{"id": "b", "name": "b", "src": s(&broken), "type": "video", "duration": 3},
                  {"id": "a", "name": "a", "src": s(&src), "type": "video", "duration": 3}],
        "clips": [{"id": "early", "mediaId": "b", "type": "video", "track": 1, "start": 0, "duration": 0.04, "in": 0},
                  {"id": "good", "mediaId": "a", "type": "video", "track": 1, "start": 0.2, "duration": 1, "in": 0}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let t = |s: f64| splice_media::Time::from_secs_f64(s).unwrap();
    for (a, b, frames) in [(0.2, 0.4, 5), (0.52, 0.56, 1)] {
        let mut o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
        o.range = Some((t(a), t(b)));
        let r = splice_engine::export(&mut e, &gpu, &p, &dir.join("r.mov"), o).expect("a range after the broken clip");
        assert_eq!(r.frames, frames, "{a}–{b}");
    }
    let mut o = ExportOptions::picture(VideoCodec::parse("prores_proxy").unwrap());
    o.range = Some((t(0.0), t(0.4)));
    assert!(splice_engine::export(&mut e, &gpu, &p, &dir.join("r.mov"), o).is_err(), "a range that uses it");
}

/// Drawing goes on beside the encoder: one that stops in the middle ends the export with what it said.
#[cfg(unix)]
#[test]
fn an_encoder_that_fails_in_the_middle_ends_the_export() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("review-encoder-fails");
    let src = codes(&dir, "a.mkv", 64, 36, 120, 128, 128);
    let p = project(simple(&src, 3.0));
    let program = dir.join("ffmpeg");
    // (Nine pictures of 64 × 36 in 4:2:0; the pipe holds some more.)
    tm::script(&program, "head -c 31104 > /dev/null; echo 'disk quota' >&2; exit 3");
    let out = dir.join("out.mp4");
    let mut o = ExportOptions::picture(VideoCodec::parse("h264_ffmpeg").unwrap());
    o.external =
        Some(splice_media::external::ExternalFfmpeg { program, h264: true, hevc: true, hevc_10bit: true, av1: None });
    let got = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let seen = got.clone();
    o.progress = Some(Box::new(move |done, _| {
        seen.store(done, std::sync::atomic::Ordering::Relaxed);
        ExportControl::Continue
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let said = splice_engine::export(&mut e, &gpu, &p, &out, o).expect_err("the encoder failed").to_string();
    assert!(said.contains("disk quota"), "{said}");
    let got = got.load(std::sync::atomic::Ordering::Relaxed);
    assert!((9..72).contains(&got), "failed after {got} pictures");
    assert!(!out.exists());
    no_partials(&dir);
}
