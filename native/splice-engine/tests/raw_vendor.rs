//! Vendor RAW through the engine with mock decoders (every platform): the Splice RAW decoder
//! contract and a program named `REDline` that stages 16-bit TIFFs, driven with the
//! reference's arguments, the window of frames the cut reads, the monitor's preview quality,
//! an in-place repair of the clip, two cards' same-named clips, and an export cancel stopping
//! the decoder and the child holding its output pipe.
//!
//! `harness = false`: this binary is also the mock decoder (`splice-raw`'s
//! `tests/support/mock_decoder.rs`), and it runs its test in a child of itself started with the
//! decoder environment already set, so nothing writes the process environment.

mod common;
#[path = "../../splice-raw/tests/support/mock_decoder.rs"]
mod mock;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};

fn project(file: &Path, format: &str, settings: Value) -> splice_model::Project {
    let v = json!({"name": "v", "width": 64, "height": 48, "fps": 24,
        "media": [{"id": "r", "name": file.file_name().unwrap().to_string_lossy(), "src": file.to_string_lossy(),
                   "type": "video", "duration": 1, "raw": true, "fps": 24, "width": 64, "height": 48, "rawFormat": format}],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "name": "A001_C002", "rawSettings": settings}]});
    splice_model::migrate::open_any(&v.to_string()).unwrap().project
}

fn arg<'a>(argv: &'a [String], name: &str) -> &'a str {
    let i = argv.iter().position(|a| a == name).unwrap_or_else(|| panic!("{name} in {argv:?}"));
    &argv[i + 1]
}

fn red(e: &mut Engine, gpu: &splice_render::Gpu, p: &splice_model::Project, frame: i64, strict: Strictness) -> f32 {
    let (tex, _, _) = e.render_frame(gpu, p, frame, 64, 48, strict).unwrap();
    let (w, _, px) = splice_render::read_texture(gpu, &tex).unwrap();
    px[((20 * w + 30) * 4) as usize]
}

fn code(v: f32) -> i64 {
    (v * 65535.0).round() as i64
}

/// The picture (of video range) and the sound of a proxy of `file`: the first two numbers of every frame, 0 to 1.
fn proxied(d: &Path, file: &Path, format: &str, settings: Value) -> (Vec<[f64; 2]>, Vec<u8>) {
    let p = project(file, format, settings);
    let (m, c) = (p.media.first().unwrap(), p.clips.first().unwrap());
    let s = splice_engine::camera_raw::effective(Some(c), m, splice_engine::camera_raw::format_of(m));
    let out = d.join("proxy.mov");
    let done = splice_engine::raw_proxy::make(m, file, &s, &out, 1, 2, Default::default(), &mut |_, _| true);
    assert_eq!(done, Ok(true));
    let film = out.to_str().unwrap();
    let to_rgb = ["-vf", "scale=in_color_matrix=bt709:in_range=tv,format=gbrp10le"];
    let px = splice_testmedia::ffmpeg_output(&[&["-i", film, "-an"], &to_rgb[..], &["-f", "rawvideo", "-"]].concat());
    let of = |f: &[u8], plane: usize| {
        let i = (plane * 32 * 24 + 32 * 12 + 16) * 2;
        f64::from(u16::from_le_bytes([f[i], f[i + 1]])) / 1023.0
    };
    let pictures = px.as_chunks::<{ 32 * 24 * 6 }>().0.iter().map(|f| [of(f, 2), of(f, 0)]).collect();
    let sound = splice_media::AudioDecoder::open(&out, None).is_ok();
    (
        pictures,
        if sound { splice_testmedia::ffmpeg_output(&["-i", film, "-vn", "-f", "f32le", "-"]) } else { Vec::new() },
    )
}

/// Proxies through makers' programs: every frame in its place, and the sound of the file.
fn proxies(d: &Path, contract: &Path, redline: &Path) {
    let near = |got: &[[f64; 2]], red: &dyn Fn(usize) -> f64, green: f64| {
        assert_eq!(got.len(), 24);
        for (n, v) in got.iter().enumerate() {
            assert!((v[0] - red(n)).abs() < 0.012 && (v[1] - green).abs() < 0.012, "frame {n}: {v:?} {}", red(n));
        }
    };
    let braw = d.join("sound.braw");
    let film = d.join("sound.mov");
    let two = ["-f", "lavfi", "-i", "color=s=64x48:r=24:d=1", "-f", "lavfi", "-i", "sine=f=330:r=48000:d=1"];
    let how = ["-c:v", "prores_ks", "-c:a", "pcm_s24le", film.to_str().unwrap()];
    splice_testmedia::ffmpeg(&[&two[..], &how[..]].concat());
    std::fs::rename(&film, &braw).unwrap();
    let first = f64::from(std::fs::read(&braw).unwrap()[0]);
    let (pictures, sound) = proxied(d, &braw, "braw", json!({"decodeUsing": "clip", "iso": 1600, "exposure": 0.5}));
    near(&pictures, &|n| (n as f64 * 2048.0 + first * 16.0) / 65535.0, 0.25 * 2.0 * 2f64.sqrt());
    let own = splice_testmedia::ffmpeg_output(&["-i", braw.to_str().unwrap(), "-vn", "-f", "f32le", "-"]);
    assert!(sound == own && own.len() == 48_000 * 4, "{} {}", sound.len(), own.len());
    let calls = mock::calls(contract);
    assert_eq!(calls.iter().map(|a| arg(a, "--start-frame")).collect::<Vec<_>>(), ["0", "12"]);
    assert!(calls.iter().all(|a| arg(a, "--width") == "32" && arg(a, "--iso") == "1600"));
    // One that FFmpeg cannot open at all, and a program that writes the whole clip each time.
    let r3d = d.join("mute.R3D");
    std::fs::write(&r3d, vec![0u8; 1024]).unwrap();
    let (pictures, sound) = proxied(d, &r3d, "r3d", json!({}));
    near(&pictures, &|n| n as f64 * 2048.0 / 65535.0, 0.25);
    assert!(sound.is_empty());
    mock::calls(redline);
    #[cfg(unix)]
    no_room(d, &braw);
    mock::calls(contract);
}

/// A disk that takes no more (here: files that may not grow any more) ends it with words, and leaves
/// nothing.
#[cfg(unix)]
fn no_room(d: &Path, file: &Path) {
    let p = project(file, "braw", json!({"decodeUsing": "clip", "iso": 500}));
    let (m, c) = (p.media.first().unwrap(), p.clips.first().unwrap());
    let s = splice_engine::camera_raw::effective(Some(c), m, splice_engine::camera_raw::format_of(m));
    let out = d.join("full").join("proxy.mov");
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let mut was = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: plain calls; `was` lives as long as they do. The signal's default would end the process.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        libc::getrlimit(libc::RLIMIT_FSIZE, &raw mut was);
        libc::setrlimit(libc::RLIMIT_FSIZE, &libc::rlimit { rlim_cur: 60_000, ..was });
    }
    let done = splice_engine::raw_proxy::make(m, file, &s, &out, 1, 2, Default::default(), &mut |_, _| true);
    // SAFETY: as above.
    unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &raw const was) };
    let why = done.unwrap_err();
    assert!(why.to_lowercase().contains("too large"), "{why}");
    assert_eq!(std::fs::read_dir(out.parent().unwrap()).unwrap().count(), 0);
}

fn body(d: &Path) {
    let contract = d.join("plain").join(format!("braw-bridge{}", std::env::consts::EXE_SUFFIX));
    let slow = d.join("slow").join(format!("crm-bridge{}", std::env::consts::EXE_SUFFIX));
    let redline = d.join("red").join(format!("REDline{}", std::env::consts::EXE_SUFFIX));
    proxies(d, &contract, &redline);
    let Some(gpu) = common::gpu() else { return };
    let braw = d.join("A001_C002.braw");
    std::fs::write(&braw, [10u8; 64]).unwrap();
    let clip = json!({"decodeUsing": "clip", "iso": 1600, "exposure": -1.0, "kelvin": 4300, "highlightRecovery": true});
    let p = project(&braw, "braw", clip.clone());
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let r = red(&mut e, &gpu, &p, 5, Strictness::Export);
    assert!((code(r) - (5 * 2048 + 10 * 16)).abs() <= 1, "{}", code(r));
    let calls = mock::calls(&contract);
    assert_eq!(calls.len(), 1);
    let a = &calls[0];
    assert_eq!(
        [arg(a, "--start-frame"), arg(a, "--frames"), arg(a, "--quality"), arg(a, "--width"), arg(a, "--iso")],
        ["5", "19", "full", "64", "1600"]
    );
    assert_eq!(
        [arg(a, "--pix-fmt"), arg(a, "--decode-using"), arg(a, "--highlight-recovery"), arg(a, "--output")],
        ["rgb48le", "clip", "1", "-"]
    );
    // The next frames come from the same run.
    red(&mut e, &gpu, &p, 6, Strictness::Export);
    assert!(mock::calls(&contract).is_empty());
    // The monitor decodes at the preview debayer.
    red(&mut e, &gpu, &p, 7, Strictness::Monitor);
    let a = &mock::calls(&contract)[0];
    assert_eq!([arg(a, "--quality"), arg(a, "--width"), arg(a, "--height")], ["half", "32", "24"]);

    // The clip repaired in place (same name, same size, its time kept): decoded again.
    let modified = std::fs::metadata(&braw).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&braw, [20u8; 64]).unwrap();
    std::fs::File::options().write(true).open(&braw).unwrap().set_modified(modified).unwrap();
    let r = red(&mut e, &gpu, &p, 6, Strictness::Export);
    assert!((code(r) - (6 * 2048 + 20 * 16)).abs() <= 1, "repaired clip: {}", code(r));
    assert_eq!(mock::calls(&contract).len(), 1, "decoded again");

    // Two cards, the same clip name, size and time: two sources.
    let (card1, card2) = (d.join("card1"), d.join("card2"));
    for (card, byte) in [(&card1, 30u8), (&card2, 40u8)] {
        std::fs::create_dir_all(card).unwrap();
        let f = card.join("A001_C002.braw");
        std::fs::write(&f, [byte; 64]).unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(modified).unwrap();
    }
    let r1 = red(&mut e, &gpu, &project(&card1.join("A001_C002.braw"), "braw", clip.clone()), 2, Strictness::Export);
    let r2 = red(&mut e, &gpu, &project(&card2.join("A001_C002.braw"), "braw", clip.clone()), 2, Strictness::Export);
    assert_eq!((code(r1), code(r2)), (2 * 2048 + 30 * 16, 2 * 2048 + 40 * 16), "each card's own picture");
    mock::calls(&contract);

    // REDline: its own options, the whole clip it writes trimmed to the window, settings it
    // cannot take named.
    let r3d = d.join("A001_C002.R3D");
    std::fs::write(&r3d, vec![0u8; 1024]).unwrap();
    let p = project(&r3d, "r3d", clip);
    let (tex, _, report) = e.render_frame(&gpu, &p, 12, 64, 48, Strictness::Export).unwrap();
    let (w, _, px) = splice_render::read_texture(&gpu, &tex).unwrap();
    assert!((px[((20 * w + 30) * 4) as usize] - 12.0 * 2048.0 / 65535.0).abs() < 1.0 / 1024.0);
    let a = &mock::calls(&redline)[0];
    assert_eq!(&a[..2], ["--i", r3d.canonicalize().unwrap().to_string_lossy().as_ref()]);
    assert_eq!(
        [arg(a, "--start"), arg(a, "--frameCount"), arg(a, "--res"), arg(a, "--format")],
        ["12", "12", "1", "1"]
    );
    assert_eq!(
        [arg(a, "--colorSpace"), arg(a, "--gammaCurve"), arg(a, "--iso"), arg(a, "--exposure")],
        ["25", "34", "1600", "-1.000"]
    );
    assert!(
        report.notices.iter().any(|n| n
            .to_string()
            .contains("A001_C002: REDline can't apply highlight recovery — exported with camera values")),
        "{:?}",
        report.notices
    );

    // The log picture as REDline gives it, unless it is to be turned into the sequence's colours.
    let shown = |e: &mut Engine, more: Value| {
        let mut s = json!({"decodeUsing": "clip", "iso": 1600, "exposure": -1.0});
        s.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        red(e, &gpu, &project(&r3d, "r3d", s), 10, Strictness::Export)
    };
    let turn = splice_model::camera_raw::TRANSFORM;
    let grey = 10.0 * 2048.0 / 65535.0;
    assert!((shown(&mut e, json!({})) - grey).abs() < 1.0 / 1024.0);
    let filmed = [f64::from(grey), 16384.0 / 65535.0, 8192.0 / 65535.0]
        .map(|v| splice_media::camera::CameraCurve::Log3G10.decode(v));
    let to = splice_media::Primaries::RedWideGamut.conversion_to(splice_media::Primaries::Bt709)[0];
    let light: f64 = to.iter().zip(filmed).map(|(m, v)| m * v).sum();
    let turned = shown(&mut e, json!({turn: true}));
    assert!((f64::from(turned) - splice_raw::color::transfer_encode(light, "rec709")).abs() < 0.02, "{turned} {light}");
    // A pair REDline cannot make is not there to be turned.
    let other = json!({turn: true, "colorSpace": "arri_wide_gamut_4", "gamma": "arri_logc4"});
    assert!((shown(&mut e, other) - grey).abs() < 1.0 / 1024.0);
    mock::calls(&redline);

    // A setting dragged at rest: only the frame on the monitor is made again.
    let frames = |e: &mut Engine, iso: u32, frame: i64| {
        red(e, &gpu, &project(&r3d, "r3d", json!({"decodeUsing": "clip", "iso": iso})), frame, Strictness::Monitor);
        mock::calls(&redline).iter().map(|a| arg(a, "--frameCount").to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(frames(&mut e, 400, 3), ["12"]);
    assert_eq!(frames(&mut e, 500, 3), ["1"]);
    assert_eq!(frames(&mut e, 500, 4), ["12"], "it goes on");

    // One whose settings nobody wants any more is ended.
    let crm = d.join("A000.crm");
    std::fs::write(&crm, [1u8; 64]).unwrap();
    let p = project(&crm, "canon_crm", json!({"decodeUsing": "clip", "iso": 900}));
    let flag = Arc::new(AtomicBool::new(false));
    let folder = slow.parent().unwrap().to_path_buf();
    let mut monitor = Engine::new(&gpu, EngineOptions::default());
    monitor.set_outdated(flag.clone());
    let watcher = std::thread::spawn(move || {
        let ids = mock::wait_for_pids(&folder, Duration::from_secs(30));
        let watches: Vec<mock::Watch> = ids.into_iter().map(mock::watch).collect();
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::remove_file(folder.join("pids"));
        watches
    });
    let started = Instant::now();
    let r = monitor.render_frame(&gpu, &p, 0, 64, 48, Strictness::Monitor).map(|_| ());
    assert!(matches!(r, Err(splice_engine::EngineError::Cancelled)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(20));
    for w in watcher.join().unwrap() {
        assert!(w.exits_within(Duration::from_secs(2)), "process {} outlived its settings", w.pid());
    }

    // Cancelling an export stops a decoder that is still running, and the child it started.
    let crm = d.join("A001.crm");
    std::fs::write(&crm, [1u8; 64]).unwrap();
    let p = project(&crm, "canon_crm", json!({"decodeUsing": "clip", "iso": 800}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut options =
        splice_engine::ExportOptions::picture(splice_engine::encode::VideoCodec::parse("prores_hq").unwrap());
    options.cancel = Some(cancel.clone());
    let folder = slow.parent().unwrap().to_path_buf();
    let flag = cancel.clone();
    // Pin both processes while they run, then cancel.
    let watcher = std::thread::spawn(move || {
        let ids = mock::wait_for_pids(&folder, Duration::from_secs(30));
        let watches: Vec<mock::Watch> = ids.into_iter().map(mock::watch).collect();
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        watches
    });
    let started = Instant::now();
    let err = splice_engine::export(&mut e, &gpu, &p, &d.join("out.mov"), options).expect_err("cancelled");
    assert!(matches!(err, splice_engine::EngineError::Cancelled), "{err}");
    assert!(started.elapsed() < Duration::from_secs(20));
    for w in watcher.join().unwrap() {
        assert!(w.exits_within(Duration::from_secs(2)), "process {} outlived the cancel", w.pid());
    }

    // The export's flag, still set, does not stay on the engine: a frame is drawn on it again, and
    // the stop the player gave it (the project closing) is the one that is in force.
    let after = project(&r3d, "r3d", json!({"decodeUsing": "clip", "iso": 400}));
    red(&mut e, &gpu, &after, 3, Strictness::Monitor);
    let closing = Arc::new(AtomicBool::new(false));
    e.stop_raw_on(closing.clone());
    let mut options =
        splice_engine::ExportOptions::picture(splice_engine::encode::VideoCodec::parse("prores_hq").unwrap());
    options.range = Some((splice_media::Time::ZERO, splice_media::Time::from_secs_f64(1.0 / 24.0).unwrap()));
    splice_engine::export(&mut e, &gpu, &after, &d.join("after.mov"), options).expect("exports");
    closing.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = e.render_frame(
        &gpu,
        &project(&r3d, "r3d", json!({"decodeUsing": "clip", "iso": 500})),
        4,
        64,
        48,
        Strictness::Monitor,
    );
    assert!(
        matches!(r, Err(splice_engine::EngineError::Cancelled)),
        "the project closing stops it: {:?}",
        r.map(|_| ())
    );
}

fn main() {
    mock::run_if_mock();
    // The test itself runs in a child started with the decoders' environment.
    if let Some(dir) = std::env::var_os("SPLICE_ENGINE_RAW_VENDOR_DIR") {
        let d = std::path::PathBuf::from(dir);
        match std::panic::catch_unwind(|| body(&d)) {
            Ok(()) => std::process::exit(0),
            Err(_) => std::process::exit(101),
        }
    }
    let d = mock::scratch("engine-raw-vendor");
    let contract = mock::install(&d, "plain", "braw-bridge");
    let slow = mock::install(&d, "slow", "crm-bridge");
    let redline = mock::install(&d, "red", "REDline");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env("SPLICE_ENGINE_RAW_VENDOR_DIR", &d)
        .env("SPLICE_BRAW_SDK", &contract)
        .env("SPLICE_CRM_CMD", &slow)
        .env("SPLICE_REDLINE", &redline)
        .env("SPLICE_DATA_DIR", &d)
        .env_remove("SPLICE_RAW_DECODERS")
        .status()
        .unwrap();
    let _ = std::fs::remove_dir_all(&d);
    if status.success() {
        println!("test vendor_decoders_through_the_engine ... ok\ntest result: ok.");
    } else {
        println!("test vendor_decoders_through_the_engine ... FAILED\ntest result: FAILED.");
        std::process::exit(1);
    }
}
