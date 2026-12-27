//! Proxies of camera RAW clips: a clip drawn from one is the picture the export makes of the
//! original, whatever its settings and however it is read, and frame for frame; and what is shown
//! when there is none that fits.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use splice_engine::plan::{SequenceId, Strictness};
use splice_engine::raw_proxy::{self, For, Reader, StandIn, StandInFor, StandInOf, look_of};
use splice_engine::{Engine, EngineOptions, NoticeKind, PlaybackSession};
use splice_model::Project;
use splice_model::camera_raw::TRANSFORM;
use splice_raw::fixtures::DngSpec;
use splice_render::Gpu;

const W: u32 = 384;
const H: u32 = 256;

fn dir(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("engine-raw-proxies-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Frames whose first patch says which it is.
fn sequence(d: &Path, frames: u32) -> PathBuf {
    let of = |i: u32| {
        let mut patches = splice_raw::fixtures::DEFAULT_PATCHES.to_vec();
        patches[0] = [0.02 + 0.03 * f64::from(i); 3];
        DngSpec { width: W, height: H, patches, frame_index: i, ..Default::default() }
    };
    let files: Vec<PathBuf> = (0..frames).map(|i| d.join(format!("A001_{:06}.dng", i + 1))).collect();
    for (i, f) in files.iter().enumerate() {
        splice_raw::fixtures::write_dng(f, &of(i as u32)).unwrap();
    }
    files[0].clone()
}

fn project(first: &Path, media: Value, settings: Value) -> Project {
    let mut m = json!({"id": "r", "name": "A001_000001.dng", "src": first.to_string_lossy(), "type": "video",
        "duration": 0.5, "raw": true, "rawFormat": "cinemadng", "fps": 24, "width": W, "height": H});
    m.as_object_mut().unwrap().extend(media.as_object().unwrap().clone());
    let v = json!({"name": "raw", "width": W, "height": H, "fps": 24, "media": [m],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0,
                   "rawSettings": settings}]});
    splice_model::migrate::open_any(&v.to_string()).expect("project opens").project
}

/// The six patches' R'G'B'.
fn patches(e: &mut Engine, gpu: &Gpu, p: &Project, f: i64, strict: Strictness) -> (Vec<[f32; 3]>, Vec<NoticeKind>) {
    let (tex, _, r) = e.render_frame(gpu, p, f, W, H, strict).expect("render");
    (read(gpu, &tex), r.notices.into_iter().map(|n| n.kind).collect())
}

fn read(gpu: &Gpu, tex: &splice_render::wgpu::Texture) -> Vec<[f32; 3]> {
    let (w, _, px) = splice_render::read_texture(gpu, tex).expect("read back");
    [(64, 80), (192, 80), (320, 80), (64, 208), (192, 208), (320, 208)]
        .map(|(x, y): (u32, u32)| {
            let i = ((y * w + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2]]
        })
        .to_vec()
}

/// The largest difference, in 8-bit codes.
fn apart(a: &[[f32; 3]], b: &[[f32; 3]]) -> f32 {
    a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| (a - b).abs() * 255.0).fold(0.0, f32::max)
}

/// What finds the stand-ins of a test: the proxies made, by look, and what was asked.
#[derive(Default)]
struct Shelf {
    made: Mutex<Vec<(u64, PathBuf)>>,
    other: Mutex<Option<StandIn>>,
    asked: Mutex<Vec<StandInFor>>,
}

fn with_proxies(gpu: &Gpu, shelf: &Arc<Shelf>) -> Engine {
    let shelf = shelf.clone();
    let find = move |_: &splice_model::schema::Media, want: StandInFor| {
        shelf.asked.lock().unwrap().push(want);
        let made = shelf.made.lock().unwrap();
        let same = made.iter().find(|(l, _)| *l == want.look);
        let same = same.map(|(_, p)| StandIn { path: p.clone(), of: StandInOf::Same });
        let other = shelf.other.lock().unwrap().clone();
        same.or(other.filter(|o| !want.readable || o.of == StandInOf::Attached && want.own))
    };
    Engine::new(gpu, EngineOptions { raw_stand_ins: Some(Arc::new(find)), ..Default::default() })
}

fn make(p: &Project, d: &Path, halvings: u8) -> (u64, PathBuf) {
    let (m, c) = (p.media.first().unwrap(), p.clips.first().unwrap());
    let format = splice_engine::camera_raw::format_of(m);
    let s = splice_engine::camera_raw::effective(Some(c), m, format);
    let (look, _) = look_of(Some(c), m);
    let path = PathBuf::from(m.src.clone());
    let dest = d.join(splice_media::proxy::raw_name(&path, look, raw_proxy::version(&path).unwrap(), halvings));
    let done = raw_proxy::make(m, &path, &s, &dest, halvings, 2, Arc::default(), &mut |_, _| true);
    assert_eq!(done, Ok(true));
    (look, dest)
}

/// Every reading, every pair of settings: the proxy's picture is the export's.
#[test]
fn a_proxys_picture_is_the_exports() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("looks");
    let first = sequence(&d, 3);
    let pairs = [
        ("rec709", "rec709"),
        ("rec2020", "rec709"),
        ("rec709", "cinemadng_log"),
        ("bmd_wide_gamut_gen5", "bmd_film_gen5"),
        ("arri_wide_gamut_3", "arri_logc3"),
    ];
    let own = [
        json!({}),
        json!({"decodeUsing": "clip", "exposure": 1.2, "kelvin": 4300, "tint": 12}),
        json!({"decodeUsing": "clip", "iso": 400, "highlightRecovery": true}),
    ];
    let lut = json!({"inputLut": {"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]}});
    let mut original = Engine::new(&gpu, EngineOptions::default());
    let mut worst = 0f32;
    for (i, (pair, own)) in pairs.iter().flat_map(|p| own.iter().map(move |o| (p, o))).enumerate() {
        let mut s = own.clone();
        s["colorSpace"] = pair.0.into();
        s["gamma"] = pair.1.into();
        let halvings = 1 + (i % 2) as u8;
        let shelf = Arc::new(Shelf::default());
        shelf.made.lock().unwrap().push(make(&project(&first, json!({}), s.clone()), &d, halvings));
        let mut e = with_proxies(&gpu, &shelf);
        // (One proxy for all readings.)
        for (turned, media) in [(true, json!({})), (false, json!({})), (true, lut.clone())] {
            let mut s = s.clone();
            s[TRANSFORM] = turned.into();
            let p = project(&first, media, s.clone());
            let want = patches(&mut original, &gpu, &p, 1, Strictness::Export).0;
            let (got, notices) = patches(&mut e, &gpu, &p, 1, Strictness::Monitor);
            let by = apart(&want, &got);
            worst = worst.max(by);
            assert!(by < 2.8, "{s} at 1/{}: {by}\n{want:?}\n{got:?}", 1 << halvings);
            assert!(notices.is_empty(), "{notices:?}");
            let (_, _, r) = e.render_frame(&gpu, &p, 1, W, H, Strictness::Monitor).unwrap();
            assert!(r.sources[0].1.ends_with(".mov") && r.sources[0].2 == 1, "{:?}", r.sources);
            // The export never asks.
            let _ = std::mem::take(&mut *shelf.asked.lock().unwrap());
            let export = patches(&mut e, &gpu, &p, 1, Strictness::Export).0;
            assert!(shelf.asked.lock().unwrap().is_empty() && apart(&export, &want) == 0.0);
        }
    }
    println!("at most {worst:.2} of 255 apart");
    let _ = std::fs::remove_dir_all(&d);
}

/// `p` in a sequence of its own, on the timeline of another.
fn nested(p: &Project) -> Project {
    let child = serde_json::to_value(splice_model::migrate::export_reference(p)).unwrap();
    let v = json!({"name": "parent", "width": W, "height": H, "fps": 24,
        "media": [{"id": "n", "name": "child", "src": "", "type": "video", "duration": 0.5, "nestedSequence": "child",
                   "nestedProject": child}],
        "clips": [{"id": "outer", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0}]});
    splice_model::migrate::open_any(&v.to_string()).unwrap().project
}

/// Black is black on a proxy, too, also under a grade that lifts it: ProRes has no lowest codes.
#[test]
fn black_stays_black_under_a_grade() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("black");
    let patches_of = [0.0, 0.0005, 0.002, 0.006, 0.02, 1.0].map(|v| [v; 3]).to_vec();
    for i in 0..2 {
        let spec = DngSpec { width: W, height: H, patches: patches_of.clone(), frame_index: i, ..Default::default() };
        splice_raw::fixtures::write_dng(&d.join(format!("A001_{:06}.dng", i + 1)), &spec).unwrap();
    }
    let first = d.join("A001_000001.dng");
    for gamma in ["rec709", "cinemadng_log"] {
        let plain = project(&first, json!({}), json!({"gamma": gamma, "colorSpace": "rec709", TRANSFORM: true}));
        let shelf = Arc::new(Shelf::default());
        shelf.made.lock().unwrap().push(make(&plain, &d, 1));
        let mut graded = serde_json::to_value(splice_model::migrate::export_reference(&plain)).unwrap();
        graded["clips"][0]["color"] = json!({"exposure": 2.0});
        let graded = splice_model::migrate::open_any(&graded.to_string()).unwrap().project;
        for (what, p, most) in [("plain", &plain, 1.2), ("graded", &graded, 2.5)] {
            let mut original = Engine::new(&gpu, EngineOptions::default());
            let want = patches(&mut original, &gpu, p, 1, Strictness::Export).0;
            let got = patches(&mut with_proxies(&gpu, &shelf), &gpu, p, 1, Strictness::Monitor).0;
            let black = apart(&want[..1], &got[..1]);
            println!("{gamma} {what}: black {black:.2}, all {:.2}", apart(&want, &got));
            assert!(black < 0.3 && apart(&want, &got) < most, "{gamma} {what}: {want:?} {got:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The picture of a nest that was kept is not shown when its clip is read in another way from the
/// same proxy: turned into the sequence's colours or not, and, its original gone, with other settings.
#[test]
fn a_nest_kept_from_before_follows_the_clips_settings() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("nest-kept");
    let first = sequence(&d, 3);
    let film = |on: bool| json!({"colorSpace": "bmd_wide_gamut_gen5", "gamma": "bmd_film_gen5", TRANSFORM: on});
    let with = |s: Value| nested(&project(&first, json!({}), s));
    let shelf = Arc::new(Shelf::default());
    let (look, made) = make(&project(&first, json!({}), film(true)), &d, 1);
    shelf.made.lock().unwrap().push((look, made.clone()));
    let mut e = with_proxies(&gpu, &shelf);
    let mut draw = |s: Value| patches(&mut e, &gpu, &with(s), 1, Strictness::Monitor).0;
    let (on, off) = (draw(film(true)), draw(film(false)));
    assert!(apart(&on, &off) > 20.0, "{on:?} {off:?}");
    assert_eq!((draw(film(true)), draw(film(false))), (on.clone(), off));
    // Every clip is shown from that one now.
    std::fs::remove_file(&first).unwrap();
    std::fs::remove_file(d.join("A001_000002.dng")).unwrap();
    std::fs::remove_file(d.join("A001_000003.dng")).unwrap();
    *shelf.other.lock().unwrap() = Some(StandIn { path: made, of: StandInOf::Another });
    let other = |ev: f64| json!({"colorSpace": "bmd_wide_gamut_gen5", "gamma": "bmd_film_gen5", "exposure": ev});
    for s in [film(true), other(0.5), film(false), film(true)] {
        let kept = draw(s.clone());
        let mut anew = with_proxies(&gpu, &shelf);
        let want = patches(&mut anew, &gpu, &with(s.clone()), 1, Strictness::Monitor).0;
        assert_eq!(kept, want, "{s}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Played, stepped back, in a nest: the frame the original would show, from the proxy alone.
#[test]
fn every_frame_is_the_originals_also_played_and_in_a_nest() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("frames");
    let first = sequence(&d, 12);
    let film = json!({"colorSpace": "bmd_wide_gamut_gen5", "gamma": "bmd_film_gen5", TRANSFORM: true});
    let p = project(&first, json!({}), film);
    let shelf = Arc::new(Shelf::default());
    shelf.made.lock().unwrap().push(make(&p, &d, 1));
    let nest = nested(&p);
    let mut original = Engine::new(&gpu, EngineOptions::default());
    let want: Vec<_> = (0..12).map(|f| patches(&mut original, &gpu, &p, f, Strictness::Export).0).collect();
    // (A monitor's picture is light.)
    let t = splice_render::Compositor::target(&gpu, W, H).unwrap();
    let light: Vec<_> = (0..12)
        .map(|f| {
            original.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(f), &t).unwrap();
            read(&gpu, &t)
        })
        .collect();
    assert!((1..12).all(|f| apart(&want[f], &want[f - 1]) > 3.0), "the frames can be told apart");
    // The original is not there any more: whatever is drawn is the proxy's.
    let away = d.join("away");
    std::fs::create_dir(&away).unwrap();
    for f in std::fs::read_dir(&d).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "dng")) {
        std::fs::rename(f.path(), away.join(f.file_name())).unwrap();
    }
    for (what, p) in [("clip", &p), ("nest", &nest)] {
        let mut e = with_proxies(&gpu, &shelf);
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        for (f, want) in light.iter().enumerate() {
            let r = session.render(&mut e, &gpu, p, p.frame_rate.frames(f as i64), &t).unwrap();
            assert!(r.notices.is_empty(), "{:?}", r.notices);
            let got = read(&gpu, &t);
            assert!(apart(&got, want) < 2.2, "{what} played, frame {f}: {got:?} {want:?}");
        }
        assert!(session.stats().ready > 6, "it was decoded ahead like any other clip: {:?}", session.stats());
        for f in (0..12).rev() {
            let got = patches(&mut e, &gpu, p, f, Strictness::Monitor).0;
            assert!(apart(&got, &want[f as usize]) < 2.0, "{what} back, frame {f}");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Which settings make another proxy, and which do not.
#[test]
fn a_look_is_what_changes_the_developed_numbers() {
    let d = dir("look");
    let first = sequence(&d, 2);
    let look = |media: Value, s: Value| {
        let p = project(&first, media, s);
        look_of(p.clips.first().map(|c| &**c), p.media.first().unwrap())
    };
    let plain = look(json!({}), json!({}));
    assert!(plain.1);
    for same in [
        json!({"debayer": "full"}),
        json!({TRANSFORM: true}),
        json!({"decodeUsing": "camera", "iso": 100, "exposure": 2, "kelvin": 3000, "tint": 9, "highlightRecovery": true}),
    ] {
        assert_eq!(look(json!({}), same.clone()), plain, "{same}");
    }
    let mut seen = vec![plain.0];
    for other in [
        json!({"gamma": "cinemadng_log"}),
        json!({"colorSpace": "rec2020"}),
        json!({"decodeUsing": "clip"}),
        json!({"decodeUsing": "clip", "iso": 100}),
        json!({"decodeUsing": "clip", "exposure": 1}),
        json!({"decodeUsing": "clip", "kelvin": 3000}),
        json!({"decodeUsing": "clip", "tint": 3}),
        json!({"decodeUsing": "clip", "highlightRecovery": true}),
    ] {
        let (l, own) = look(json!({}), other.clone());
        assert!(!own && !seen.contains(&l), "{other}");
        seen.push(l);
    }
    assert!(!seen.contains(&look(json!({"fps": 25}), json!({})).0), "other frames at the same times");

    // What the files are now: any frame of them, changed in place.
    let was = raw_proxy::version(&first).unwrap();
    assert_eq!(raw_proxy::version(&first), Some(was));
    let second = d.join("A001_000002.dng");
    let at = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(&second).unwrap().set_modified(at).unwrap();
    let now = raw_proxy::version(&first).unwrap();
    assert_ne!(now, was);
    std::fs::remove_file(&second).unwrap();
    assert_ne!(raw_proxy::version(&first).unwrap(), now);
    let braw = d.join("B.braw");
    std::fs::write(&braw, "x").unwrap();
    let was = raw_proxy::version(&braw).unwrap();
    std::fs::write(d.join("B.sidecar"), "{}").unwrap();
    assert_ne!(raw_proxy::version(&braw).unwrap(), was, "its settings file is a part of its look");
    let _ = std::fs::remove_dir_all(&d);
}

/// Linear light has no proxy, a still has none, and a job given up leaves nothing.
#[test]
fn what_is_not_made_says_why() {
    let d = dir("not");
    let first = sequence(&d, 6);
    let go = |s: Value, step: &mut dyn FnMut(u64, u64) -> bool, cancel: Arc<AtomicBool>| {
        let p = project(&first, json!({}), s);
        let m = p.media.first().unwrap();
        let s =
            splice_engine::camera_raw::effective(p.clips.first().map(|c| &**c), m, splice_raw::RawFormat::Cinemadng);
        let r = raw_proxy::make(m, &first, &s, &d.join("p.mov"), 1, 2, cancel, step);
        let left = std::fs::read_dir(&d).unwrap().flatten().filter(|f| f.path().extension().is_none_or(|e| e != "dng"));
        assert_eq!(left.count(), usize::from(r == Ok(true)), "{r:?}");
        r
    };
    let why = go(json!({"gamma": "linear"}), &mut |_, _| true, Arc::default()).unwrap_err();
    assert!(why.contains("linear light"), "{why}");
    assert_eq!(go(json!({}), &mut |n, _| n < 3, Arc::default()), Ok(false));
    let cancel = Arc::new(AtomicBool::new(false));
    std::fs::write(d.join("A001_000004.dng"), "broken").unwrap();
    let why = go(json!({}), &mut |_, _| true, cancel.clone()).unwrap_err();
    assert!(!why.contains("video") && why.len() > 5, "the decoder's own reason: {why}");
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(go(json!({}), &mut |_, _| true, cancel), Ok(false));
    let _ = std::fs::remove_dir_all(&d);
}

/// No proxy in the clip's look: the original. Only without one that can be shown, another, and said.
#[test]
fn a_proxy_in_another_look_is_never_shown_without_a_word() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("other");
    let first = sequence(&d, 3);
    let bright = json!({"decodeUsing": "clip", "exposure": 1.5});
    let (plain, bright) = (project(&first, json!({}), json!({})), project(&first, json!({}), bright));
    let mut original = Engine::new(&gpu, EngineOptions::default());
    let want = [&plain, &bright].map(|p| patches(&mut original, &gpu, p, 1, Strictness::Export).0);
    let shelf = Arc::new(Shelf::default());
    let path = make(&plain, &d, 1).1;
    *shelf.other.lock().unwrap() = Some(StandIn { path: path.clone(), of: StandInOf::Another });
    let mut e = with_proxies(&gpu, &shelf);
    let (got, notices) = patches(&mut e, &gpu, &bright, 1, Strictness::Monitor);
    assert!(apart(&got, &want[1]) < 0.5 && notices.is_empty(), "the original: {notices:?}");
    // It cannot be read: the one there is, with a word.
    std::fs::rename(&first, d.join("gone")).unwrap();
    for f in ["A001_000002.dng", "A001_000003.dng"] {
        std::fs::remove_file(d.join(f)).unwrap();
    }
    let mut e = with_proxies(&gpu, &shelf);
    let (got, notices) = patches(&mut e, &gpu, &bright, 1, Strictness::Monitor);
    assert!(apart(&got, &want[0]) < 2.0, "{got:?}");
    assert!(matches!(&notices[..], [NoticeKind::Warning(w)] if w.contains("other RAW settings")), "{notices:?}");
    assert!(e.render_frame(&gpu, &bright, 1, W, H, Strictness::Export).is_err(), "never in an export");
    // An attached one is somebody else's film, as large as it likes: placed as the original is.
    let theirs = d.join("theirs.mp4");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=0x4060a0:s=192x128:r=24:d=0.125",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        theirs.to_str().unwrap(),
    ]);
    *shelf.other.lock().unwrap() = Some(StandIn { path: theirs, of: StandInOf::Attached });
    let (got, notices) = patches(&mut e, &gpu, &plain, 1, Strictness::Monitor);
    assert!(notices.is_empty() && got.iter().all(|p| apart(&[*p], &[[0.251, 0.376, 0.627]]) < 6.0), "{got:?}");
    // One that cannot be read is none.
    std::fs::write(d.join("no.mov"), "no film").unwrap();
    *shelf.other.lock().unwrap() = Some(StandIn { path: d.join("no.mov"), of: StandInOf::Another });
    let (_, notices) = patches(&mut e, &gpu, &bright, 1, Strictness::Monitor);
    assert!(notices.iter().any(|n| matches!(n, NoticeKind::Warning(w) if w.contains("offline"))), "{notices:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Blackmagic's cameras write a proxy beside a RAW clip: in the log of the clip, which the file names in
/// tags of theirs only, and with black around a picture of another shape, which it says, too. It is
/// shown as the clip would be: in its colours, and edge to edge.
#[test]
fn a_cameras_own_proxy_is_shown_as_its_clip_would_be() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("camera");
    // The clip's shape is 3:2: 1620 × 1080 of the proxy's pictures.
    let film = |name: &str, border: bool, science: &str| {
        let mut picture = String::from("color=c=0x606060:s=1620x1080:r=24:d=0.5,format=yuv444p");
        for (i, c) in ["808080", "a07060", "506070", "406040", "9090b0", "303030"].iter().enumerate() {
            picture += &format!(",drawbox={}:{}:540:540:0x{c}:fill", i % 3 * 540, i / 3 * 540);
        }
        if border {
            picture += ",pad=1920:1080:150:0:black";
        }
        let science = format!("com.blackmagic-design.camera.colorScience=Blackmagic Cinema Camera 6K, {science}");
        let mut args = vec!["-f", "lavfi", "-i", &picture, "-c:v", "libx264", "-qp", "4", "-pix_fmt", "yuv420p"];
        args.extend(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]);
        args.extend(["-metadata", "com.apple.proapps.customgamma=com.blackmagic-design.camera.filmlog"]);
        args.extend(["-metadata", &science, "-movflags", "use_metadata_tags"]);
        let to = d.join(name);
        args.push(to.to_str().unwrap());
        splice_testmedia::ffmpeg(&args);
        if border {
            splice_testmedia::clean_aperture(&to, 1620, 1080, (1920, 1080));
        }
        to
    };
    let braw = json!({"name": "B001.braw", "rawFormat": "braw"});
    let clip = |settings: Value| project(&d.join("B001.braw"), braw.clone(), settings);
    let ordinary = |film: &Path, input: &str| {
        let m = json!({"raw": false, "rawFormat": null, "inputColor": {"space": input}});
        project(film, m, json!({}))
    };
    let plain = film("plain.mp4", false, "Color Science Gen 5");
    let (mut e, shelf) = (Engine::new(&gpu, EngineOptions::default()), Arc::new(Shelf::default()));
    let log = patches(&mut e, &gpu, &ordinary(&plain, "blackmagic-film5"), 1, Strictness::Monitor).0;
    let flat = patches(&mut e, &gpu, &ordinary(&plain, "rec709"), 1, Strictness::Monitor).0;
    assert!(apart(&log, &flat) > 20.0, "{log:?} {flat:?}");
    let mut shown = with_proxies(&gpu, &shelf);
    let own = film("B001.mp4", true, "Color Science Gen 5");
    let older = film("older.mp4", true, "Color Science Gen 4");
    for (film, settings, want) in [
        (&own, json!({}), &log),
        // Not turned into the sequence's colours: as its own log pictures are then.
        (&own, json!({TRANSFORM: false}), &flat),
        // Another curve, that nobody here knows: as it is.
        (&older, json!({}), &flat),
    ] {
        *shelf.other.lock().unwrap() = Some(StandIn { path: film.clone(), of: StandInOf::Attached });
        let p = clip(settings.clone());
        let (got, notices) = patches(&mut shown, &gpu, &p, 1, Strictness::Monitor);
        assert!(apart(&got, want) < 2.5 && notices.is_empty(), "{film:?} {settings}: {got:?} {want:?} {notices:?}");
        let (tex, _, _) = shown.render_frame(&gpu, &p, 1, W, H, Strictness::Monitor).unwrap();
        let (w, _, px) = splice_render::read_texture(&gpu, &tex).unwrap();
        for (x, i) in [(1, 0), (2, 0), (W - 3, 2), (W - 2, 2)] {
            let at = ((80 * w + x) * 4) as usize;
            assert!(apart(&[[px[at], px[at + 1], px[at + 2]]], &[want[i]]) < 6.0, "no black at column {x}");
        }
    }
    // The film itself, on the same timeline as it were, still has its black.
    let (tex, _, _) =
        shown.render_frame(&gpu, &ordinary(&own, "blackmagic-film5"), 1, W, H, Strictness::Monitor).unwrap();
    let (w, _, px) = splice_render::read_texture(&gpu, &tex).unwrap();
    assert!(px[((128 * w + 5) * 4) as usize] < 0.02);
    let _ = std::fs::remove_dir_all(&d);
}

/// A thumbnail's picture is small, and read as the monitors read the clip.
#[test]
fn a_thumbnail_is_a_small_picture_of_the_look() {
    let d = dir("thumb");
    let first = sequence(&d, 3);
    let film = json!({"colorSpace": "bmd_wide_gamut_gen5", "gamma": "bmd_film_gen5", TRANSFORM: true});
    let p = project(&first, json!({}), film);
    let (m, c) = (p.media.first().unwrap(), p.clips.first().map(|c| &**c));
    let s = splice_engine::camera_raw::effective(c, m, splice_raw::RawFormat::Cinemadng);
    let mut r = Reader::open(m, &first, &s, For::Thumbnail, 1, Arc::default()).unwrap();
    let f = r.picture(2).unwrap().unwrap();
    assert_eq!((f.width, f.height), (W / 8, H / 8));
    assert!(!matches!(r.color(c, m).transfer, splice_media::Transfer::Bt709), "log, and read as log");
    let _ = std::fs::remove_dir_all(&d);
}

/// What proxies of 6K cost. (Release: `cargo test --release -p splice-engine --test raw_proxies --
/// --ignored --nocapture`.) The frames lie in memory by then: a slow disk comes on top.
#[test]
#[ignore = "a measurement"]
fn the_cost_of_6k() {
    let d = dir("6k");
    let film = json!({"colorSpace": "bmd_wide_gamut_gen5", "gamma": "bmd_film_gen5"});
    // Eight noisy frames, again and again: what is flat would be small and quick.
    let mut noise = 0x2545_f491_4f6c_dd1du64;
    for tile in [None, Some((512, 512))] {
        let e = d.join(if tile.is_some() { "ljpeg" } else { "plain" });
        std::fs::create_dir(&e).unwrap();
        for i in 0..8u32 {
            let f = e.join(format!("A001_{:06}.dng", i + 1));
            let spec = DngSpec { width: 6144, height: 3456, frame_index: i, ljpeg_tile: tile, ..Default::default() };
            splice_raw::fixtures::write_dng(&f, &spec).unwrap();
            if tile.is_none() {
                let mut b = std::fs::read(&f).unwrap();
                let strip = b.len() - 6144 * 3456 * 3 / 2;
                // (The lower six of twelve bits.)
                for px in b[strip..].as_chunks_mut::<3>().0 {
                    noise ^= noise << 13;
                    noise ^= noise >> 7;
                    noise ^= noise << 17;
                    px[1] ^= (noise as u8) & 0x30;
                    px[2] ^= (noise >> 8) as u8 & 0x3f;
                }
                std::fs::write(&f, b).unwrap();
            }
        }
        for i in 8..96 {
            std::fs::hard_link(e.join(format!("A001_{:06}.dng", i % 8 + 1)), e.join(format!("A001_{:06}.dng", i + 1)))
                .unwrap();
        }
        let first = e.join("A001_000001.dng");
        let p = project(&first, json!({"width": 6144, "height": 3456, "duration": 4}), film.clone());
        for halvings in [1, 2] {
            let t = std::time::Instant::now();
            let path = make(&p, &d, halvings).1;
            let (s, size) = (t.elapsed().as_secs_f64(), std::fs::metadata(&path).unwrap().len());
            println!(
                "{}, 1/{}: {:.0} s for a minute of 24 a second, {:.0} MB",
                if tile.is_some() { "lossless JPEG, flat" } else { "uncompressed, noisy" },
                1 << halvings,
                s * 15.0,
                size as f64 * 15.0 / 1e6
            );
        }
        let (m, c) = (p.media.first().unwrap(), p.clips.first().unwrap());
        let s = splice_engine::camera_raw::effective(Some(c), m, splice_raw::RawFormat::Cinemadng);
        let t = std::time::Instant::now();
        let mut r = Reader::open(m, &first, &s, For::Thumbnail, 1, Arc::default()).unwrap();
        r.picture(3).unwrap().unwrap();
        println!("a thumbnail, opening the clip too: {:.0?}", t.elapsed());
    }
    // How far apart two neighbouring codes of log are once they are a Rec. 709 picture of 8 bits.
    for bits in [8, 10] {
        let most = f64::from((1u32 << bits) - 1);
        let shown = |code: f64| {
            let light = splice_media::camera::CameraCurve::BmdFilm5.decode(code / most);
            splice_raw::color::transfer_encode(light.clamp(0.0, 1.0), "rec709") * 255.0
        };
        let step = |stops: f64| {
            let code = (splice_raw::color::transfer_encode(0.18 * 2f64.powf(stops), "bmd_film_gen5") * most).floor();
            shown(code + 1.0) - shown(code)
        };
        let at = [-6.0, -4.0, -2.0, 0.0, 2.0].map(|s| format!("{s:+} stops: {:.1}", step(s)));
        println!("{bits} bits, steps in codes of 255: {}", at.join(", "));
    }
    let _ = std::fs::remove_dir_all(&d);
}
