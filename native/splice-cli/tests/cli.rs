//! The `splice` command: ranges as timecodes and frames, `validate` refusing what `export`
//! refuses, files that are read never written over, and Ctrl-C or SIGTERM cancelling an export
//! without touching its destination.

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

/// A picture's name makes a folder of them, in that format, and the folder is what is named.
#[test]
fn a_pictures_name_makes_an_image_sequence() {
    let dir = tm::scratch("cli-pictures");
    let p = write(&dir, "p.json", &project(&source(&dir, 1), 1.0));
    for (name, folder, file) in
        [("a.tif", "a", "a_000005.tif"), ("a.dpx", "a 2", "a_000005.dpx"), ("b.exr", "b", "b_000005.exr")]
    {
        let o = splice(&["export", &s(&p), &s(&dir.join(name)), "--range", "f:0-f:5"]);
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(o.status.success(), "{name}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(said.starts_with(&format!("wrote {}: 5 frames", dir.join(folder).display())), "{said}");
        assert_eq!(std::fs::read_dir(dir.join(folder)).unwrap().count(), 5, "{name}");
        assert!(dir.join(folder).join(file).is_file(), "{name}");
        // Only a DPX has a place for the timecode: nothing is claimed of the others.
        let starts = said.contains("(starts at 01:00:00:00)");
        assert!(starts == name.ends_with(".dpx") && (starts || said.contains("(no timecode)")), "{name}: {said}");
    }
    // They are Rec. 709: what else is asked for is refused, in words.
    for space in ["pq", "hlg"] {
        let to = dir.join("hdr.png");
        let o = splice(&["export", &s(&p), &s(&to), "--color-space", space]);
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(!o.status.success() && said.contains("A sequence of PNG pictures cannot carry HDR"), "{space}: {said}");
        assert!(!said.contains("Pictures(") && !dir.join("hdr").exists(), "{said}");
    }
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
fn ctrl_c_and_sigterm_cancel_an_export_and_leave_the_destination_alone() {
    let dir = tm::scratch("cli-ctrl-c");
    let src = source(&dir, 20);
    let p = write(&dir, "p.json", &project(&src, 20.0));
    let out = dir.join("out.mov");
    // `timeout` sends its signal twice at once: that is not a second, impatient Ctrl-C.
    for signals in [&["-INT"][..], &["-TERM", "-TERM"]] {
        std::fs::write(&out, b"an earlier delivery").unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_splice"))
            .args(["export", &s(&p), &s(&out), "--codec", "prores_hq"])
            .env("SPLICE_GPU", "software")
            .spawn()
            .unwrap();
        // Wait until the partial file exists, then interrupt.
        let started = std::time::Instant::now();
        let partial = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains("splice-partial"))
        };
        while !partial() && started.elapsed().as_secs() < 60 && child.try_wait().unwrap().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(partial(), "the export never started writing");
        for signal in signals {
            Command::new("kill").args([*signal, child.id().to_string().as_str()]).status().unwrap();
        }
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(130), "{signals:?}: {status:?}");
        assert_eq!(std::fs::read(&out).unwrap(), b"an earlier delivery");
        assert!(!partial(), "{signals:?}: the partial file was left behind");
    }
}

/// Every file `splice` writes, over every file the project reads, by any name: refused before
/// any work. Any other file is replaced.
#[test]
fn nothing_that_is_read_is_written_over() {
    let dir = tm::scratch("cli-guard");
    std::fs::create_dir_all(dir.join("media/deep")).unwrap();
    std::fs::create_dir_all(dir.join("project")).unwrap();
    let src = source(&dir, 1);
    // By an absolute path, under the media root, relative to the project, in a nested sequence,
    // and as a file:// address beside another path; only the first is in the sequence exported.
    let read: Vec<PathBuf> =
        ["camera.mov", "media/deep/b roll.mov", "project/beside.mov", "nested.mov", "the original.mov"]
            .map(|n| dir.join(n))
            .into();
    for f in &read {
        std::fs::copy(&src, f).unwrap();
    }
    let mut v = project(&read[0], 1.0);
    let media = v["media"].as_array_mut().unwrap();
    media.push(json!({"id": "b", "name": "b", "src": "/media/deep/b%20roll.mov", "type": "video", "duration": 1}));
    media.push(json!({"id": "r", "name": "r", "src": "beside.mov", "type": "video", "duration": 1}));
    media.push(json!({"id": "f", "name": "f", "src": format!("file://{}", s(&read[4])).replace(' ', "%20"),
        "path": s(&read[0]), "type": "video", "duration": 1}));
    media.push(json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 1,
        "nestedProject": project(&read[3], 1.0)}));
    let p = write(&dir.join("project"), "p.json", &v);
    let mut names: Vec<PathBuf> = read.iter().cloned().chain([p.clone()]).collect();
    names.push(dir.join("project/../camera.mov"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&read[0], dir.join("link.mov")).unwrap();
        names.push(dir.join("link.mov"));
    }
    std::fs::hard_link(&read[0], dir.join("hard.mov")).unwrap();
    names.push(dir.join("hard.mov"));
    if cfg!(windows) {
        names.push(dir.join("CAMERA.MOV"));
    }
    let bytes = |f: &Path| std::fs::read(f).unwrap();
    let before: Vec<Vec<u8>> = read.iter().chain([&p]).map(|f| bytes(f)).collect();
    let listed = || std::fs::read_dir(&dir).unwrap().count() + std::fs::read_dir(dir.join("project")).unwrap().count();
    let count = listed();
    let root = s(&dir.join("media"));
    let (fine, project_file) = (s(&dir.join("fine.mov")), s(&p));
    for name in names.iter().map(|n| s(n)) {
        let name = name.as_str();
        let quick = ["--codec", "prores_proxy", "--container", "mov", "--media-root", root.as_str()];
        for args in [
            [&["export", project_file.as_str(), name][..], &quick].concat(),
            [&["export", project_file.as_str(), &fine, "--report", name][..], &quick].concat(),
            vec!["render-frame", &project_file, name, "--at", "0", "--media-root", &root],
            vec!["convert", &project_file, name, "--media-root", &root],
        ] {
            let o = splice(&args);
            let err = String::from_utf8_lossy(&o.stderr).into_owned();
            assert_eq!(o.status.code(), Some(2), "{args:?}: {err}");
            assert!(err.contains("will not write over it"), "{args:?}: {err}");
        }
    }
    let after: Vec<Vec<u8>> = read.iter().chain([&p]).map(|f| bytes(f)).collect();
    assert!(before == after, "a file that is read has changed");
    assert_eq!(listed(), count, "nothing was made: refused before any work");
    // An ordinary file is replaced without a question, a report beside it too.
    let report = s(&dir.join("report.json"));
    for f in [&fine, &report] {
        std::fs::write(f, b"an earlier delivery").unwrap();
    }
    let args = ["export", &project_file, &fine, "--report", &report, "--codec", "prores_proxy", "--media-root", &root];
    let o = splice(&args);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(frames(Path::new(&fine)), 25);
    assert!(serde_json::from_slice::<Value>(&bytes(Path::new(&report))).is_ok());
}

/// An export says on one line which clips have their noise reduced without having been measured.
#[test]
fn an_export_names_the_clips_whose_noise_is_not_measured() {
    let dir = tm::scratch("cli-noise");
    let src = source(&dir, 1);
    let media =
        |id: &str| json!({"id": id, "name": format!("{id}.mov"), "src": s(&src), "type": "video", "duration": 1});
    let clip = |id: &str, media: &str, start: f64, denoise: Value| json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 0.2, "in": 0, "denoise": denoise});
    let level = json!([1.0, 1.0, 1.0, 1.0, 1.0]);
    let own = json!({"noise": {"luma": 1.0, "lumaGrain": 45.0, "color": 1.0, "colorGrain": 40.0, "levels": level}});
    let clips = json!([
        clip("1", "a", 0.0, json!({})),
        clip("2", "b", 0.2, json!({})),
        clip("3", "a", 0.4, json!({})),
        clip("4", "c", 0.6, own),
        clip("5", "d", 0.8, json!({})),
    ]);
    let mut v = project(&src, 1.0);
    (v["media"], v["clips"]) = (json!([media("a"), media("b"), media("c"), media("d")]), clips);
    let p = write(&dir, "p.json", &v);
    let said = |range: &str| {
        let out = dir.join("o.mov");
        let _ = std::fs::remove_file(&out);
        let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--range", range]);
        assert!(o.status.success());
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        err.lines().filter(|l| l.contains("is not measured")).map(str::to_string).collect::<Vec<_>>()
    };
    let lines = said("f:0-f:20");
    assert!(lines.len() == 1 && lines[0].contains("The noise of a.mov and b.mov is not measured"), "{lines:?}");
    assert!(said("f:15-f:20").is_empty(), "the clip in the range has its own");
}

/// Corners that stand still where the surface was not found are said, for a movie and for one frame.
#[test]
fn an_export_says_that_corners_do_not_go_along() {
    let dir = tm::scratch("cli-still");
    let mut v = project(&source(&dir, 1), 1.0);
    let key = |t: f64, v: f64| json!({"time": t, "value": v, "interp": "hold"});
    v["clips"][0]["keyframes"] = json!({"pin.x1": [key(0.0, 5.0)], "pin.found": [key(0.0, 1.0), key(0.4, 0.0)]});
    let p = write(&dir, "p.json", &v);
    let said = |args: &[&str]| {
        let o = splice(args);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success(), "{err}");
        err.contains("its corners do not go along")
    };
    let (movie, frame) = (s(&dir.join("o.mov")), s(&dir.join("f.png")));
    for (range, at, still) in [("f:0-f:10", "f:9", false), ("f:5-f:15", "f:10", true)] {
        let _ = std::fs::remove_file(&movie);
        assert_eq!(said(&["export", &s(&p), &movie, "--codec", "prores_proxy", "--range", range]), still, "{range}");
        let _ = std::fs::remove_file(&frame);
        assert_eq!(said(&["render-frame", &s(&p), &frame, "--at", at]), still, "{at}");
    }
}

/// A report never takes the exported file's place, by any name; refused before rendering.
#[test]
fn a_report_is_never_the_exported_file() {
    let dir = tm::scratch("cli-two-outputs");
    let src = source(&dir, 1);
    let p = write(&dir, "p.json", &project(&src, 1.0));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let out = dir.join("out.mov");
    let mut names = vec![out.clone(), dir.join("sub/../out.mov")];
    if cfg!(windows) {
        names.push(dir.join("OUT.MOV"));
    }
    let refused = |report: &Path| {
        let o = splice(&["export", &s(&p), &s(&out), "--report", &s(report), "--codec", "prores_proxy"]);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.code() == Some(2) && err.contains("is the exported file"), "{}: {err}", report.display());
    };
    for report in &names {
        refused(report);
        assert!(!out.exists(), "refused before any work");
    }
    std::fs::write(&out, b"an earlier delivery").unwrap();
    std::fs::hard_link(&out, dir.join("hard.mov")).unwrap();
    names.push(dir.join("hard.mov"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&out, dir.join("link.mov")).unwrap();
        names.push(dir.join("link.mov"));
    }
    for report in &names {
        refused(report);
    }
    assert_eq!(std::fs::read(&out).unwrap(), b"an earlier delivery");
}

/// A frame, a converted project and a report take their place only when complete.
#[test]
fn small_outputs_never_leave_half_a_file() {
    let dir = tm::scratch("cli-small-outputs");
    let src = source(&dir, 1);
    let p = s(&write(&dir, "p.json", &project(&src, 1.0)));
    let left = || {
        let names = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        names.filter(|n| n.starts_with('.')).collect::<Vec<_>>()
    };
    let movie = s(&dir.join("movie.mov"));
    // Whoever could read and write the file replaced still can (the movie's too).
    #[cfg(unix)]
    let (set, mode) = {
        use std::os::unix::fs::PermissionsExt as _;
        (
            |p: &Path| std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o606)).unwrap(),
            |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777,
        )
    };
    #[cfg(unix)]
    {
        std::fs::write(&movie, b"an earlier one").unwrap();
        set(Path::new(&movie));
    }
    for name in ["f.png", "f.exr", "f.rgba16f", "n.json", "r.json"] {
        let (out, kept) = (dir.join(name), dir.join(format!("kept-{name}")));
        std::fs::write(&out, b"an earlier one").unwrap();
        std::fs::hard_link(&out, &kept).unwrap();
        #[cfg(unix)]
        set(&out);
        let to = s(&out);
        let args = match name {
            "n.json" => vec!["convert", &p, &to],
            "r.json" => vec!["export", &p, &movie, "--codec", "prores_proxy", "--report", &to],
            _ => vec!["render-frame", &p, &to, "--at", "0"],
        };
        // No room for a single byte (nor for a software GPU, so only where none is used).
        #[cfg(unix)]
        if name == "n.json" {
            let o = Command::new("sh")
                .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$@\"", "sh", env!("CARGO_BIN_EXE_splice")])
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(o.status.code(), Some(2), "{name}: {}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(std::fs::read(&out).unwrap(), b"an earlier one", "{name}: whole after a failed write");
        }
        let o = splice(&args);
        assert!(o.status.success(), "{name}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(std::fs::read(&out).unwrap().len() > 100, "{name}");
        // The new file took the name: nothing was written into the earlier one.
        assert_eq!(std::fs::read(&kept).unwrap(), b"an earlier one", "{name}");
        assert!(left().is_empty(), "{name}: {:?}", left());
        #[cfg(unix)]
        assert_eq!(mode(&out), 0o606, "{name}");
    }
    #[cfg(unix)]
    assert_eq!(mode(Path::new(&movie)), 0o606);
    // The movie is finished when its report cannot be written, and the message says so.
    std::fs::remove_file(&movie).unwrap();
    let report = s(&dir.join("r".repeat(245)));
    let o = splice(&["export", &p, &movie, "--codec", "prores_proxy", "--report", &report]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(
        o.status.code() == Some(2) && err.contains(&format!("The movie is finished: {movie}. Its report")),
        "{err}"
    );
    assert!(err.contains(&report) && Path::new(&movie).metadata().unwrap().len() > 1000, "{err}");
    // A pipe and a device are written directly.
    #[cfg(unix)]
    {
        let o = splice(&["convert", &p, "/dev/stdout"]);
        assert!(o.status.success() && String::from_utf8_lossy(&o.stdout).contains("\"clips\""));
        assert!(splice(&["render-frame", &p, "/dev/null", "--at", "0"]).status.code() == Some(2), "no format");
        let o = splice(&["export", &p, &movie, "--codec", "prores_proxy", "--report", "/dev/null"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        // A log that the shell opened keeps what it holds, and gets the rest after it.
        let log = dir.join("log.txt");
        // (Links too: one to the name, one to that in its own folder.)
        let (link, second) = (dir.join("to-stdout"), dir.join("to-link"));
        std::os::unix::fs::symlink("/dev/stdout", &link).unwrap();
        std::os::unix::fs::symlink("to-stdout", &second).unwrap();
        let links = [link.to_str().unwrap(), second.to_str().unwrap()];
        for name in ["/dev/stdout", "/dev/fd/1", "/proc/self/fd/1"].into_iter().chain(links) {
            if !Path::new(name).exists() {
                continue;
            }
            std::fs::write(&log, "before\n").unwrap();
            let to = std::fs::File::options().append(true).open(&log).unwrap();
            let args = ["export", &p, &movie, "--codec", "prores_proxy", "--report", name];
            let mut c = Command::new(env!("CARGO_BIN_EXE_splice"));
            c.env("SPLICE_GPU", std::env::var("SPLICE_GPU").unwrap_or_else(|_| "software".into()));
            assert!(c.args(args).stdout(to).status().unwrap().success());
            let held = std::fs::read_to_string(&log).unwrap();
            let parts = ["before\n{", "\"frames\"", "}wrote "].map(|t| held.find(t));
            assert!(parts.is_sorted() && parts[0] == Some(0), "{name}: {held}");
        }
        // The errors' stream is the other one.
        let o = splice(&["convert", &p, "/dev/stderr"]);
        assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains("\"clips\""));
        assert!(!String::from_utf8_lossy(&o.stdout).contains("\"clips\""));
    }
}

/// Nor does a movie or a report let anyone read or write who could not before, by an access list: the
/// earlier file's is kept, and one the folder gives every new file is not given to them.
#[cfg(target_os = "linux")]
#[test]
fn nobody_gains_access_to_what_an_export_replaces() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tm::scratch("cli-access");
    let p = s(&write(&dir, "p.json", &project(&source(&dir, 1), 1.0)));
    let access = |p: &Path| (p.metadata().unwrap().permissions().mode() & 0o777, tm::access_list(p));
    for (name, mode, shared) in [("shared", 0o600, true), ("in-a-shared-folder", 0o640, false)] {
        let folder = dir.join(name);
        std::fs::create_dir(&folder).unwrap();
        let files = [folder.join("o.mov"), folder.join("o.json")];
        for f in &files {
            std::fs::write(f, b"an earlier one").unwrap();
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        if !(if shared { files.iter().all(|f| tm::share(f)) } else { tm::share(&folder) }) {
            println!("no access lists on this file system: not tested");
            return;
        }
        let before = files.each_ref().map(|f| access(f));
        assert_eq!(before[0].1.is_some(), shared);
        let o = splice(&["export", &p, &s(&files[0]), "--codec", "prores_proxy", "--report", &s(&files[1])]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(files.each_ref().map(|f| access(f)), before, "{name}");
        assert!(files.iter().all(|f| f.metadata().unwrap().len() > 100), "written");
    }
}

/// A developed RAW frame goes neither over its source nor among the frames beside it.
#[test]
fn a_developed_frame_never_joins_its_sequence() {
    let dir = tm::scratch("cli-raw-guard");
    let frames = [1, 2].map(|n| dir.join(format!("A001_{n:04}.dng")));
    for f in &frames {
        std::fs::write(f, b"camera").unwrap();
    }
    for out in [&frames[0], &frames[1], &dir.join("A001_0003.dng")] {
        let o = splice(&["raw", "develop", &s(&frames[0]), &s(out)]);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.code() == Some(2) && err.contains("Splice will not write"), "{err}");
    }
    assert!(frames.iter().all(|f| std::fs::read(f).unwrap() == b"camera"));
}

/// The centre pixel of an export's first frame, decoded to 8-bit RGB by FFmpeg.
/// `splice raw check` says what is wrong, keeps every path out of its report, and does not write the
/// report over the clip. (With a library that works it is tested in `splice-braw/tests/bridge.rs`.)
#[test]
fn a_raw_check_says_what_is_wrong_without_naming_anybody() {
    let dir = tm::scratch("cli-raw-check").join("Someone Private");
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("Secret scene.braw");
    std::fs::write(&clip, "not a clip").unwrap();
    let library = dir.join(if cfg!(windows) { "BlackmagicRawAPI.dll" } else { "libBlackmagicRawAPI.so" });
    std::fs::write(&library, "not a library").unwrap();
    let report = dir.join("report.txt");
    let run = |to: &Path| {
        Command::new(env!("CARGO_BIN_EXE_splice"))
            .args(["raw", "check", &s(&clip), "--report", &s(to)])
            .env("SPLICE_DATA_DIR", dir.join("data"))
            .env("SPLICE_BRAW_SDK", &library)
            .env_remove("SPLICE_RAW_DECODERS")
            .output()
            .unwrap()
    };
    let out = run(&report);
    let text = std::fs::read_to_string(&report).unwrap();
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("PROBLEM  no library to use."), "{text}");
    assert!(text.contains("Install Blackmagic RAW"), "{text}");
    for name in ["Someone", "Secret"] {
        assert!(!text.contains(name), "{text}");
    }
    assert!(!run(&clip).status.success(), "the report took the clip's place");
    assert_eq!(std::fs::read(&clip).unwrap(), b"not a clip");
}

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
fn captions_are_burned_in_when_asked() {
    let dir = tm::scratch("cli-burn-captions");
    let mut v = project(&source(&dir, 1), 1.0);
    v["captions"] = json!([{"id": "c", "text": "HHHHHH", "start": 0, "duration": 1}]);
    v["captionStyle"] = json!({"fontSize": 20, "color": "#ff0000", "shadow": false, "box": true,
        "boxColor": "#ff0000", "boxOpacity": 100});
    let p = write(&dir, "p.json", &v);
    let red = |name: &str, more: &[&str]| {
        let out = dir.join(name);
        let (from, to) = (s(&p), s(&out));
        let o = splice(&[&["export", &from, &to, "--codec", "prores_hq"], more].concat());
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let [r, g, b] = centre_rgb(&out, 32, 30);
        r > 200 && g < 60 && b < 60
    };
    assert!(red("burned.mov", &["--burn-captions"]));
    assert!(!red("clean.mov", &[]), "not unless asked");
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

/// A block of separated sound that turns out to be damaged when it is read: the finished export says so.
#[test]
fn an_export_says_afterwards_that_separated_sound_was_damaged() {
    use splice_audio::parts::{Store, grid};
    use splice_model::separate::SeparateInto;
    let dir = tm::scratch("cli-separated");
    let (wav, mut project) = with_sound(&dir);
    project["clips"][1]["separate"] = json!({"into": "voice", "rest": -60});
    let (p, parts, out) = (write(&dir, "p.json", &project), dir.join("separated"), dir.join("out.mov"));
    let source = splice_models::Content::of(&wav).unwrap().name();
    let block = parts.join(format!("{source}-sound.{}/0.part", grid(SeparateInto::Voice).name));
    std::fs::create_dir_all(block.parent().unwrap()).unwrap();
    std::fs::write(&block, "no part").unwrap();
    assert!(Store::new(&parts).of_file(&wav, false, SeparateInto::Voice).unwrap().missing([0]).is_empty());
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--separated", &s(&parts), "--json"]);
    let (err, words) = (String::from_utf8_lossy(&o.stderr).into_owned(), "The separated sound of “tone”");
    assert!(o.status.success() && err.matches(words).count() == 1, "{err}");
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(report["warnings"].to_string().contains(words), "{report}");
    // Now it is known before; pictures have no sound to say it of.
    let (seen, pictures) =
        (["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--separated", &s(&parts)], dir.join("x.png"));
    assert_eq!(String::from_utf8_lossy(&splice(&seen).stderr).matches(words).count(), 1);
    let o = splice(&["export", &s(&p), &s(&pictures), "--codec", "png", "--separated", &s(&parts)]);
    assert!(o.status.success() && !String::from_utf8_lossy(&o.stderr).contains(words));
}

/// A picture's mask without its map refuses the export, and what the sound lacks is said beside it.
#[test]
fn an_export_that_lacks_a_map_and_separated_sound_names_both() {
    let dir = tm::scratch("cli-both");
    let (_, mut project) = with_sound(&dir);
    project["clips"][1]["separate"] = json!({"into": "voice", "rest": -60});
    project["clips"][0]["effects"] = json!({"masks": [{"shape": "depth", "far": 50}]});
    let (p, out) = (write(&dir, "p.json", &project), dir.join("out.mov"));
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(!o.status.success() && !out.exists(), "{err}");
    assert!(
        err.contains("The separated sound of “tone”") && err.contains("the depth its mask uses is not worked out"),
        "{err}"
    );
    // Nor can it show what a magic mask was to hide: it has none of the outlines that Splice made.
    let click = json!({"time": 0, "x": 50, "y": 50, "keep": true, "object": 0});
    let hides = json!({"shape": "subject", "invert": true, "clicks": [click]});
    project["clips"][0]["effects"] = json!({ "masks": [hides] });
    let p = write(&dir, "q.json", &project);
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    let named = err.contains("The separated sound of “tone”") && err.contains("press Follow through the clip");
    assert!(!o.status.success() && !out.exists() && named, "{err}");
}

/// Where a magic mask lost what it is to hide, the export is refused with the frames, before anything is
/// written, unless the command says that they may be seen.
#[test]
fn an_export_that_would_show_what_is_hidden_is_refused_unless_told_to() {
    use splice_engine::maps::{Content, Data, Frames, Map, Maps, STORE_DIR};
    let dir = tm::scratch("cli-lost");
    let src = source(&dir, 1);
    let clicks: Vec<splice_model::maps::Click> =
        serde_json::from_value(json!([{"time": 0, "x": 50, "y": 50, "keep": true, "object": 0}])).unwrap();
    let about = splice_engine::subject::about(&clicks, &Content::of(&src).unwrap());
    let film = Frames::open(&src, 64).unwrap();
    let mut w = Maps::new(dir.join(STORE_DIR)).write(&about).unwrap();
    for n in 0..25 {
        let lost = n >= 20;
        let map = Map { width: 64, height: 36, data: Data::Subject(vec![if lost { 0 } else { 255 }; 64 * 36]) };
        w.put_found(n, film.span(n as usize), &map, u8::from(lost)).unwrap();
    }
    let mut project = project(&src, 1.0);
    let map = json!({"id": about.id(), "source": [0, 1]});
    project["clips"][0]["effects"] =
        json!({"masks": [{"shape": "subject", "invert": true, "clicks": clicks, "map": map}]});
    let (p, out) = (write(&dir, "p.json", &project), dir.join("out.mov"));
    let export = |more: &[&str]| {
        let args = ["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--media-root", &s(&dir)].map(str::to_owned);
        let args: Vec<&str> = args.iter().map(String::as_str).chain(more.iter().copied()).collect();
        let o = splice(&args);
        (o.status.success(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (done, err) = export(&[]);
    assert!(!done && !out.exists(), "{err}");
    assert!(err.contains("was not found in 5 frames (01:00:00:20 to 01:00:00:24)"), "{err}");
    assert!(err.trim_end().ends_with("Export it like this? Then add --lost-agreed."), "{err}");
    let (done, err) = export(&["--range", "f:0-f:20"]);
    assert!(done && frames(&out) == 20, "{err}");
    let (done, err) = export(&["--lost-agreed"]);
    assert!(done && frames(&out) == 25, "{err}");
    // One picture is written all the same, with a word of it.
    for (at, lost) in [("f:22", true), ("f:3", false)] {
        let png = dir.join(format!("{lost}.png"));
        let o = splice(&["render-frame", &s(&p), &s(&png), "--at", at, "--media-root", &s(&dir)]);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success() && png.exists(), "{err}");
        let said = err.contains("warning: ") && err.contains("was not found in one frame (01:00:00:22)");
        assert_eq!(said, lost, "{err}");
    }
    // It was said to this one export.
    assert!(!export(&[]).0);
    let o = splice(&["export"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("--lost-agreed: export also the frames where"));
}

/// A project of an earlier Splice, which showed a phone's film on its side: what was drawn on it may hide
/// nothing now that the film stands, so an export asks.
#[test]
fn an_export_of_a_film_that_stands_since_asks_first() {
    let dir = tm::scratch("cli-upright");
    let (lies, src) = (source(&dir, 1), dir.join("phone.mov"));
    tm::ffmpeg(&["-display_rotation", "-90", "-i", &s(&lies), "-c", "copy", &s(&src)]);
    let (first, p) = (write(&dir, "first.json", &project(&src, 1.0)), dir.join("p.splice"));
    assert!(splice(&["convert", &s(&first), &s(&p)]).status.success());
    let out = dir.join("out.mov");
    let export = |more: &[&str]| {
        let (p, out) = (s(&p), s(&out));
        let o = splice(&[&["export", &p, &out, "--codec", "prores_proxy"], more].concat());
        (o.status.success(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (done, err) = export(&[]);
    assert!(done, "one that is made now asks nothing: {err}");
    std::fs::remove_file(&out).unwrap();
    // As 0.2.0-alpha.3 saved it.
    let mut old: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    old["writtenBy"] = "0.2.0-alpha.3".into();
    std::fs::write(&p, old.to_string()).unwrap();
    let (done, err) = export(&[]);
    assert!(!done && !out.exists() && err.contains("It stands upright now"), "{err}");
    assert!(err.trim_end().ends_with("Export it like this? Then add --lost-agreed."), "{err}");
    let (done, err) = export(&["--lost-agreed"]);
    assert!(done && frames(&out) == 25, "{err}");
    // One picture is written all the same, with a word of it.
    let png = dir.join("one.png");
    let o = splice(&["render-frame", &s(&p), &s(&png), "--at", "f:3"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success() && png.exists() && err.contains("warning: "), "{err}");
    assert!(err.contains("It stands upright now"), "{err}");
}

/// `splice export` writes the samples every export writes (`splice_audio::deliver`; the
/// application's are compared with it in its own tests), with every sound tool in use, and says
/// when they clip.
#[test]
fn an_export_writes_the_sound_every_export_does_and_says_when_it_clips() {
    let dir = tm::scratch("cli-sound-tools");
    let json: Value = serde_json::from_str(&tm::sound_tools(&dir)).unwrap();
    let p = write(&dir, "p.json", &json);
    let project = splice_model::migrate::import_reference(&json, Default::default()).unwrap().project;
    let (out, report) = (dir.join("out.mov"), dir.join("report.json"));
    let base =
        ["export", &s(&p), &s(&out), "--codec", "prores_proxy", "--json", "--report", &s(&report)].map(str::to_owned);
    for (more, ceiling, loudness) in [
        (&["--ceiling", "off"][..], None, None),
        (&[], Some(-1.0), None),
        (&["--ceiling", "-3", "--loudness", "-20"], Some(-3.0), Some(-20.0)),
    ] {
        let args: Vec<&str> = base.iter().map(String::as_str).chain(more.iter().copied()).collect();
        let o = splice(&args);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success(), "{more:?}: {err}");
        let finishing = splice_audio::deliver::Finishing { ceiling, loudness, ..Default::default() };
        let files = splice_audio::source::MediaProvider::new(|m| Some(PathBuf::from(&m.src)));
        let never = std::sync::atomic::AtomicBool::new(false);
        let span = (0, tm::SOUND_TOOLS_FRAMES);
        let mut d =
            splice_audio::deliver::program(&project, span, finishing, std::sync::Arc::new(files), &never, || ())
                .unwrap();
        let mut want = vec![0f32; span.1 as usize * 1920 * 2];
        d.source.read(0, &mut want).unwrap();
        let want: Vec<i32> =
            want.iter().map(|x| (f64::from(x.clamp(-1.0, 1.0)) * 8_388_607.0).round() as i32).collect();
        assert!(tm::samples_24(&out) == want, "{more:?}: not the same samples");
        // Said where a person and where a program reads it, or nowhere.
        let clips = ceiling.is_none();
        let said = d.handed.warnings();
        assert_eq!(said.iter().any(|w| w.contains("clips")), clips, "{said:?}");
        assert_eq!(err.contains("warning: The sound clips in the file: it goes up to"), clips, "{more:?}: {err}");
        for text in [o.stdout, std::fs::read(&report).unwrap()] {
            let v: Value = serde_json::from_slice(&text).unwrap();
            assert_eq!(v["warnings"], json!(said), "{more:?}");
            assert_eq!(v["frames"], json!(tm::SOUND_TOOLS_FRAMES), "the report is whole");
        }
    }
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

/// A project of the reference application names the original in `originalSrc` and its own proxy
/// in `src`: the proxy is never what is exported.
#[test]
fn a_missing_original_is_refused_though_its_proxy_is_here() {
    let dir = tm::scratch("cli-proxy-only");
    let proxy = source(&dir, 2);
    let original = dir.join("original.mov");
    let mut p = project(&proxy, 2.0);
    p["media"][0]["originalSrc"] = json!(s(&original));
    let p = write(&dir, "proxy.json", &p);
    let out = dir.join("out.mov");
    let export = || splice(&["export", &s(&p), &s(&out), "--codec", "prores_proxy"]);
    let o = export();
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.code() == Some(1) && err.contains("original") && err.contains("Relink"), "{err}");
    assert!(!out.exists());
    std::fs::copy(&proxy, &original).unwrap();
    let o = export();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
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
    // The sound's bit rate is the one asked for (noise, so that it needs it).
    tm::ffmpeg(&["-f", "lavfi", "-i", "anoisesrc=r=48000:d=2:a=0.3", "-ac", "2", "-c:a", "pcm_s24le", &s(&wav)]);
    let rate = |asked: &str| -> f64 {
        let o = splice(&[&to[..], &["--audio-bitrate", asked]].concat());
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let probe = tm::ffprobe_json(&["-show_streams", "-select_streams", "a", &s(&out)]);
        let v: Value = serde_json::from_str(&probe).unwrap();
        v["streams"][0]["bit_rate"].as_str().unwrap().parse().unwrap()
    };
    let (low, high) = (rate("64000"), rate("192000"));
    assert!((50e3..80e3).contains(&low) && (160e3..220e3).contains(&high), "asked 64 and 192 kb/s: {low}, {high}");
    // Turned off, the preset says why it cannot.
    let o = splice(&["export", &s(&p), &s(&out), "--codec", "h264_ffmpeg", "--ffmpeg", "off"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn a_raw_bench_of_no_frames_is_a_usage_error() {
    let o = splice(&["raw", "bench", "none.dng", "--frames", "0"]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
}

/// The program and its tests have the stack that `windows_stack.rs` asks for.
#[cfg(all(windows, target_env = "msvc"))]
#[test]
fn the_main_thread_has_the_stack_it_has_elsewhere() {
    for exe in [PathBuf::from(env!("CARGO_BIN_EXE_splice")), std::env::current_exe().unwrap()] {
        assert_eq!(tm::main_stack(&exe), 8 << 20, "{}", exe.display());
    }
}
