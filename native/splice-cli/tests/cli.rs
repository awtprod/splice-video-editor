//! The `splice` command: ranges as timecodes and frames, `validate` refusing what `export`
//! refuses, and Ctrl-C cancelling an export without touching its destination.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use splice_testmedia as tm;

fn splice(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_splice"))
        .args(args)
        .env("SPLICE_GPU", std::env::var("SPLICE_GPU").unwrap_or_else(|_| "software".into()))
        .output()
        .expect("run splice")
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn write(dir: &Path, name: &str, v: &Value) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, v.to_string()).unwrap();
    p
}

fn source(dir: &Path, seconds: u32) -> PathBuf {
    let p = dir.join("a.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=s=64x36:r=25:d={seconds}"),
        "-c:v",
        "prores_ks",
        "-profile:v",
        "0",
        &s(&p),
    ]);
    p
}

fn project(src: &Path, seconds: f64) -> Value {
    json!({
        "name": "cli", "width": 64, "height": 36, "fps": 25, "startTimecode": 90000,
        "media": [{"id": "a", "name": "a", "src": s(src), "type": "video", "duration": seconds}],
        "clips": [{"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": seconds, "in": 0}]
    })
}

fn frames(path: &Path) -> u64 {
    let out = splice(&["probe", &s(path)]);
    let v: Value = serde_json::from_slice(&out.stdout).expect("probe json");
    v["video"]["frame_count"].as_u64().unwrap()
}

#[test]
fn ranges_take_timecodes_frames_and_seconds() {
    let dir = tm::scratch("cli-ranges");
    let src = source(&dir, 2);
    let p = write(&dir, "p.json", &project(&src, 2.0));
    for (range, want) in [("01:00:00:01-01:00:00:04", 3), ("f:2-f:9", 7), ("f:2:f:9", 7), ("0.2:0.4", 5)] {
        let out = dir.join("r.mov");
        let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--range", range, "--json"]);
        assert!(o.status.success(), "{range}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(frames(&out), want, "{range}");
    }
    let o = splice(&["export", &s(&p), &s(&dir.join("x.mov")), "--range", "01:00:00:01:01:00:00:04"]);
    assert_eq!(o.status.code(), Some(2), "an ambiguous range is a usage error");
    // --no-timecode: no label in the report either.
    let o = splice(&["export", &s(&p), &s(&dir.join("n.mov")), "--codec", "prores_proxy", "--no-timecode", "--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["timecode"].is_null(), "{v}");
}

#[test]
fn validate_refuses_what_export_refuses() {
    let dir = tm::scratch("cli-validate");
    let src = source(&dir, 1);
    let mut empty = project(&src, 1.0);
    empty["clips"] = json!([]);
    let broken = dir.join("broken.mov");
    std::fs::write(&broken, b"not a movie").unwrap();
    let mut corrupt = project(&src, 1.0);
    corrupt["media"][0]["src"] = json!(s(&broken));
    let mut missing = project(&src, 1.0);
    missing["media"][0]["src"] = json!(s(&dir.join("gone.mov")));
    for (name, v) in [("empty", &empty), ("corrupt", &corrupt), ("missing", &missing)] {
        let p = write(&dir, &format!("{name}.json"), v);
        let validate = splice(&["validate", &s(&p)]);
        let export = splice(&["export", &s(&p), &s(&dir.join("o.mov")), "--codec", "prores_proxy"]);
        assert_eq!(export.status.code(), Some(1), "{name}: export");
        assert_eq!(
            validate.status.code(),
            Some(1),
            "{name}: validate said {}",
            String::from_utf8_lossy(&validate.stdout)
        );
    }
    let ok = write(&dir, "ok.json", &project(&src, 1.0));
    assert!(splice(&["validate", &s(&ok)]).status.success());
}

#[cfg(unix)]
#[test]
fn ctrl_c_cancels_an_export_and_leaves_the_destination_alone() {
    let dir = tm::scratch("cli-ctrl-c");
    let src = source(&dir, 20);
    let p = write(&dir, "p.json", &project(&src, 20.0));
    let out = dir.join("out.mov");
    std::fs::write(&out, b"an earlier delivery").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_splice"))
        .args(["export", &s(&p), &s(&out), "--codec", "prores_hq"])
        .env("SPLICE_GPU", "software")
        .spawn()
        .unwrap();
    // Wait until the partial file exists, then interrupt.
    let started = std::time::Instant::now();
    let partial = || {
        std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("splice-partial"))
    };
    while !partial() && started.elapsed().as_secs() < 60 && child.try_wait().unwrap().is_none() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(partial(), "the export never started writing");
    Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(130), "{status:?}");
    assert_eq!(std::fs::read(&out).unwrap(), b"an earlier delivery");
    assert!(!partial(), "the partial file was left behind");
}

/// The centre pixel of an export's first frame, decoded to 8-bit RGB by FFmpeg.
fn centre_rgb(path: &Path, x: u32, y: u32) -> [i32; 3] {
    let raw = tm::ffmpeg_output(&[
        "-i",
        &s(path),
        "-frames:v",
        "1",
        "-vf",
        &format!("format=rgb24,crop=1:1:{x}:{y}"),
        "-f",
        "rawvideo",
        "-",
    ]);
    [raw[0] as i32, raw[1] as i32, raw[2] as i32]
}

#[test]
fn reference_projects_read_untagged_footage_as_the_reference_does() {
    let dir = tm::scratch("cli-reference-colour");
    // Untagged limited-range 1280×720, Y'CbCr 110/90/180 (the review's fixture).
    let src = dir.join("hd.mkv");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=1280x720:r=25",
        "-frames:v",
        "2",
        "-vf",
        "geq=lum=110:cb=90:cr=180",
        "-c:v",
        "ffv1",
        &s(&src),
    ]);
    let reference = |opacity: f64| {
        json!({
            "name": "colour", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "a", "name": "a", "src": s(&src), "type": "video", "duration": 0.08}],
            "clips": [{"id": "c1", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 0.08, "in": 0,
                       "opacity": opacity}]
        })
    };
    // The reference's own exports of this project (decoded the same way): opaque 192/81/31,
    // half opacity over black 94/39/16.
    for (opacity, want) in [(100.0, [192, 81, 31]), (50.0, [94, 39, 16])] {
        let p = write(&dir, "ref.json", &reference(opacity));
        let out = dir.join("ref.mov");
        let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_hq"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let got = centre_rgb(&out, 32, 18);
        for k in 0..3 {
            assert!((got[k] - want[k]).abs() <= 2, "opacity {opacity}: {got:?} vs the reference's {want:?}");
        }
    }
    // Converting writes the reading into the native project.
    let p = write(&dir, "ref.json", &reference(100.0));
    let native = dir.join("native.json");
    let o = splice(&["convert", &s(&p), &s(&native)]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&native).unwrap()).unwrap();
    assert_eq!(v["media"][0]["colorMatrix"], "bt601", "{v}");
    // A native project without the setting keeps the engine's default (BT.709 at 720 lines).
    v["media"][0].as_object_mut().unwrap().remove("colorMatrix");
    let fresh = write(&dir, "fresh.json", &v);
    let out = dir.join("fresh.mov");
    assert!(splice(&["export", &s(&fresh), &s(&out), "--codec", "prores_hq"]).status.success());
    let got = centre_rgb(&out, 32, 18);
    for (k, want) in [201, 88, 27].iter().enumerate() {
        assert!((got[k] - want).abs() <= 2, "native default: {got:?}");
    }
}

/// RMS level (dBFS) of a file's first sound channel between two times, measured by FFmpeg.
fn level(path: &Path, from: f64, to: f64) -> f64 {
    let raw = tm::ffmpeg_output(&[
        "-i",
        &s(path),
        "-map",
        "0:a:0",
        "-af",
        &format!("atrim={from}:{to},pan=mono|c0=c0"),
        "-f",
        "f32le",
        "-",
    ]);
    let samples: Vec<f64> = raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b) as f64).collect();
    assert!(!samples.is_empty(), "{} has no sound", path.display());
    10.0 * (samples.iter().map(|v| v * v).sum::<f64>() / samples.len() as f64).log10()
}

/// Two seconds of picture and a 1 kHz tone at -20 dBFS, then silence, on A1.
fn with_sound(dir: &Path) -> (PathBuf, Value) {
    let src = source(dir, 2);
    let wav = dir.join("tone.wav");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc='if(lt(t,1),0.14142*sin(2*PI*1000*t),0)|if(lt(t,1),0.14142*sin(2*PI*1000*t),0)':s=48000:d=2",
        "-c:a",
        "pcm_s24le",
        &s(&wav),
    ]);
    let mut p = project(&src, 2.0);
    p["media"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "s", "name": "tone", "src": s(&wav), "type": "audio", "duration": 2}));
    p["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "t", "mediaId": "s", "type": "audio", "track": -1, "start": 0, "duration": 2, "in": 0}));
    (wav, p)
}

#[test]
fn an_export_carries_the_mix_at_the_sources_level() {
    let dir = tm::scratch("cli-sound");
    let (wav, project) = with_sound(&dir);
    let p = write(&dir, "p.json", &project);
    let out = dir.join("out.mov");
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success(), "{err}");
    assert!(!err.contains("silent"), "{err}");
    let (want, got) = (level(&wav, 0.1, 0.9), level(&out, 0.1, 0.9));
    assert!((want + 20.0).abs() < 0.1 && (got - want).abs() < 0.05, "source {want:.2} dB, export {got:.2} dB");
    assert!(level(&out, 1.1, 1.9) < -100.0, "the source's silent second is silent in the file");
    // A range starts the sound where it starts the picture.
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--range", "0.8:1.8"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!((level(&out, 0.0, 0.2) - want).abs() < 0.1 && level(&out, 0.21, 0.9) < -100.0);
}

#[test]
fn a_silent_or_missing_sound_is_never_silent_about_it() {
    let dir = tm::scratch("cli-no-sound");
    let (wav, project) = with_sound(&dir);
    let out = dir.join("out.mov");
    // Nothing audible: written, and said.
    let mut muted = project.clone();
    muted["clips"].as_array_mut().unwrap().pop();
    let p = write(&dir, "muted.json", &muted);
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success() && err.contains("sound track is silent"), "{err}");
    // No sound asked for: no track, nothing to warn about.
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--no-audio"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success() && !err.contains("silent"), "{err}");
    // The sound file is gone: refused, and the file already there is left alone.
    std::fs::remove_file(&wav).unwrap();
    std::fs::write(&out, b"an earlier delivery").unwrap();
    let p = write(&dir, "gone.json", &project);
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("sound") && err.contains("tone"), "{err}");
    // The picture's file is gone too: that is what is said, as before the export had sound.
    for f in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()) {
        if f.extension().is_some_and(|e| e == "mov" || e == "mkv" || e == "mp4") && f != out {
            std::fs::remove_file(f).unwrap();
        }
    }
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.code() == Some(1) && err.contains("Media file is unavailable"), "{err}");
    assert_eq!(std::fs::read(&out).unwrap(), b"an earlier delivery");
}

#[test]
fn h264_through_the_users_ffmpeg_carries_picture_sound_and_timecode() {
    if !tm::has_encoder("libx264") {
        eprintln!("SKIP: the test ffmpeg has no libx264");
        return;
    }
    let dir = tm::scratch("cli-external");
    let (wav, project) = with_sound(&dir);
    let p = write(&dir, "p.json", &project);
    let out = dir.join("out.mp4");
    // (Named: CI does not have it on PATH.)
    let own = tm::ffmpeg_program();
    let to = ["export", &s(&p), &s(&out), "--codec", "h264_ffmpeg", "--ffmpeg", &own];
    let o = splice(&[&to[..], &["--audio-bitrate", "320000", "--json"]].concat());
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(report["encode"]["encoder"].as_str().unwrap().starts_with("libx264"), "{report}");
    assert_eq!((report["frames"].as_u64(), report["timecode"].as_str()), (Some(50), Some("01:00:00:00")));
    assert_eq!(frames(&out), 50);
    assert!((level(&out, 0.1, 0.9) - level(&wav, 0.1, 0.9)).abs() < 0.2);
    // Turned off, the preset says why it cannot.
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "h264_ffmpeg", "--ffmpeg", "off"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
}
