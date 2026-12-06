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

fn body(d: &Path) {
    let contract = d.join("plain").join(format!("braw-bridge{}", std::env::consts::EXE_SUFFIX));
    let slow = d.join("slow").join(format!("crm-bridge{}", std::env::consts::EXE_SUFFIX));
    let redline = d.join("red").join(format!("REDline{}", std::env::consts::EXE_SUFFIX));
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

    // Cancelling an export stops a decoder that is still running, and the child it started.
    let crm = d.join("A001.crm");
    std::fs::write(&crm, [1u8; 64]).unwrap();
    let p = project(&crm, "canon_crm", json!({"decodeUsing": "clip", "iso": 800}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut options = splice_engine::ExportOptions::new(splice_engine::encode::VideoCodec::parse("prores_hq").unwrap());
    options.cancel = Some(cancel.clone());
    let pids = slow.parent().unwrap().join("pids");
    let flag = cancel.clone();
    let watch = pids.clone();
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(30);
        while !watch.is_file() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let started = Instant::now();
    let err = splice_engine::export(&mut e, &gpu, &p, &d.join("out.mov"), options).expect_err("cancelled");
    assert!(matches!(err, splice_engine::EngineError::Cancelled), "{err}");
    assert!(started.elapsed() < Duration::from_secs(20));
    let ids: Vec<u32> =
        std::fs::read_to_string(&pids).unwrap().split_whitespace().map(|p| p.parse().unwrap()).collect();
    let until = Instant::now() + Duration::from_secs(2);
    while ids.iter().any(|&p| mock::alive(p)) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    for id in ids {
        assert!(!mock::alive(id), "process {id} outlived the cancel");
    }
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
