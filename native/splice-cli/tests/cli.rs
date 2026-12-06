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
