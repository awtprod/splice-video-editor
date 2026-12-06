//! Vendor RAW through the engine with mock decoders (Unix: the mocks are Python scripts): the
//! Splice RAW decoder contract (stdout `rgb48le`) and a program named `REDline` that stages
//! 16-bit TIFFs, driven with the reference's arguments, the window of frames the cut reads,
//! the monitor's preview quality, and an export cancel stopping the decoder and its children.
//! One test in this binary: it sets the decoder environment before anything else runs.
#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};

const CONTRACT: &str = r#"#!/usr/bin/env python3
import os, sys, json, struct, time
a = sys.argv[1:]
opt = {a[i][2:]: a[i + 1] for i in range(0, len(a) - 1, 2) if a[i].startswith('--')}
with open(os.environ['SPLICE_MOCK_LOG'], 'a') as f:
    f.write(json.dumps(a) + '\n')
if os.environ.get('SPLICE_MOCK_SLOW'):
    os.system('sleep 30 &')
    time.sleep(30)
w, h, start, n = int(opt['width']), int(opt['height']), int(opt['start-frame']), int(opt['frames'])
gain = int(opt['iso']) / 800 * 2 ** float(opt['exposure'])
for i in range(n):
    px = struct.pack('<HHH', ((start + i) * 2048) & 0xFFFF, min(65535, int(0x4000 * gain)), 0x2000)
    sys.stdout.buffer.write(px * (w * h))
"#;

const REDLINE: &str = r#"#!/usr/bin/env python3
import os, sys, json, struct
a = sys.argv[1:]
opt = {a[i][2:]: a[i + 1] for i in range(0, len(a) - 1, 2) if a[i].startswith('--')}
with open(os.environ['SPLICE_MOCK_LOG'], 'a') as f:
    f.write(json.dumps(a) + '\n')
w, h = 64, 48
def tiff(path, level):
    data = struct.pack('<HHH', level, 0x4000, 0x2000) * (w * h)
    entries = [(256, 4, 1, w), (257, 4, 1, h), (259, 3, 1, 1), (262, 3, 1, 2), (273, 4, 1, 0),
               (277, 3, 1, 3), (278, 4, 1, h), (279, 4, 1, len(data))]
    bits_at = 8 + 2 + 12 * (len(entries) + 1) + 4
    data_at = bits_at + 6
    out = bytearray(b'II' + struct.pack('<HI', 42, 8) + struct.pack('<H', len(entries) + 1))
    for tag, typ, cnt, val in sorted(entries + [(258, 3, 3, bits_at)]):
        val = data_at if tag == 273 else val
        out += struct.pack('<HHI', tag, typ, cnt) + (struct.pack('<HH', val, 0) if typ == 3 and tag != 258 else struct.pack('<I', val))
    out += struct.pack('<I', 0) + struct.pack('<HHH', 16, 16, 16) + data
    open(path, 'wb').write(out)
# Writes the whole clip, ignoring the range (the engine trims it to the window).
for i in range(24):
    tiff(os.path.join(opt['outDir'], 'frame_%06d.tif' % i), i * 2048)
"#;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn project(file: &Path, format: &str, settings: Value) -> splice_model::Project {
    let v = json!({"name": "v", "width": 64, "height": 48, "fps": 24,
        "media": [{"id": "r", "name": file.file_name().unwrap().to_string_lossy(), "src": file.to_string_lossy(),
                   "type": "video", "duration": 1, "raw": true, "fps": 24, "width": 64, "height": 48, "rawFormat": format}],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "name": "A001_C002", "rawSettings": settings}]});
    splice_model::migrate::open_any(&v.to_string()).unwrap().project
}

fn logged(log: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let out = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let _ = std::fs::remove_file(log);
    out
}

fn arg<'a>(argv: &'a [String], name: &str) -> &'a str {
    let i = argv.iter().position(|a| a == name).unwrap_or_else(|| panic!("{name} in {argv:?}"));
    &argv[i + 1]
}

#[test]
fn vendor_decoders_get_the_reference_arguments_and_the_window_the_cut_reads() {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("engine-raw-vendor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let have_python = std::process::Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success());
    if !have_python {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "python3 is required");
        return;
    }
    let contract = script(&d, "braw-bridge", CONTRACT);
    let redline = script(&d, "REDline", REDLINE);
    let log = d.join("argv.log");
    // SAFETY: the only test in this binary sets these before it starts the GPU or the engine,
    // so no other thread is reading the environment.
    unsafe {
        std::env::set_var("SPLICE_BRAW_SDK", &contract);
        std::env::set_var("SPLICE_REDLINE", &redline);
        std::env::set_var("SPLICE_MOCK_LOG", &log);
        std::env::set_var("SPLICE_DATA_DIR", &d);
    }
    let Some(gpu) = common::gpu() else { return };
    let braw = d.join("A001_C002.braw");
    std::fs::write(&braw, b"not a real braw").unwrap();
    let clip = json!({"decodeUsing": "clip", "iso": 1600, "exposure": -1.0, "kelvin": 4300, "highlightRecovery": true});
    let p = project(&braw, "braw", clip.clone());
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (tex, _, _) = e.render_frame(&gpu, &p, 5, 64, 48, Strictness::Export).unwrap();
    let (w, _, px) = splice_render::read_texture(&gpu, &tex).unwrap();
    let red = px[((20 * w + 30) * 4) as usize];
    assert!((red - 5.0 * 2048.0 / 65535.0).abs() < 1.0 / 1024.0, "{red}");
    let calls = logged(&log);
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
    e.render_frame(&gpu, &p, 6, 64, 48, Strictness::Export).unwrap();
    assert!(logged(&log).is_empty());
    // The monitor decodes at the preview debayer.
    e.render_frame(&gpu, &p, 7, 64, 48, Strictness::Monitor).unwrap();
    let a = &logged(&log)[0];
    assert_eq!([arg(a, "--quality"), arg(a, "--width"), arg(a, "--height")], ["half", "32", "24"]);

    // REDline: its own options, the whole clip it writes trimmed to the window, settings it
    // cannot take named.
    let r3d = d.join("A001_C002.R3D");
    std::fs::write(&r3d, vec![0u8; 1024]).unwrap();
    let p = project(&r3d, "r3d", clip);
    let (tex, _, report) = e.render_frame(&gpu, &p, 12, 64, 48, Strictness::Export).unwrap();
    let (w, _, px) = splice_render::read_texture(&gpu, &tex).unwrap();
    assert!((px[((20 * w + 30) * 4) as usize] - 12.0 * 2048.0 / 65535.0).abs() < 1.0 / 1024.0);
    let a = &logged(&log)[0];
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

    // Cancelling an export stops a decoder that is still running, with what it started.
    // SAFETY: as above; the engine's decode threads do not read the environment.
    unsafe { std::env::set_var("SPLICE_MOCK_SLOW", "1") };
    let p = project(&braw, "braw", json!({"decodeUsing": "clip", "iso": 800}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut options = splice_engine::ExportOptions::new(splice_engine::encode::VideoCodec::parse("prores_hq").unwrap());
    options.cancel = Some(cancel.clone());
    let flag = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let out = d.join("out.mov");
    let err = splice_engine::export(&mut e, &gpu, &p, &out, options).expect_err("cancelled");
    assert!(matches!(err, splice_engine::EngineError::Cancelled), "{err}");
    assert!(started.elapsed().as_secs() < 10);
    let left =
        std::process::Command::new("pgrep").args(["-f", "sleep 30"]).output().map(|o| o.stdout).unwrap_or_default();
    assert!(left.is_empty(), "left running: {}", String::from_utf8_lossy(&left));
    let _ = std::fs::remove_dir_all(&d);
}
