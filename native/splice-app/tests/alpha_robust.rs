//! The review's reproductions for the crash hook and the file picker, each in a process of its
//! own (the panic hook, the environment and the injected delays are process-wide). On Linux
//! the child runs with the review's delay hook preloaded (every `fsync` takes 0.9 s, or in the tests
//! of slow folders one folder does not answer until the test lets it), built with the system C compiler; without one
//! the delays are left out.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::gui::{browser_listed, harness, press, type_text};
use egui::{Key, Modifiers};
use egui_kittest::kittest::Queryable as _;
use splice_app::commands::Command;
use splice_app::dialogs::{Dialog, Purpose};

/// The review's `delay.c`.
const DELAY_C: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <dirent.h>
#include <unistd.h>
#include <string.h>
#include <stdlib.h>
DIR *opendir(const char *n){const char *s=getenv("SPLICE_SLOW_DIR");if(s&&!strcmp(n,s)){const char *u=getenv("SPLICE_SLOW_UNTIL");for(int i=0;u&&i<6000&&access(u,F_OK);i++)usleep(10000);}return ((DIR*(*)(const char*))dlsym(RTLD_NEXT,"opendir"))(n);}
int fsync(int fd){if(!getenv("SPLICE_SLOW_DIR"))usleep(900000);return ((int(*)(int))dlsym(RTLD_NEXT,"fsync"))(fd);}
"#;

/// The delay hook as a shared library, if this system can build it.
fn delay_hook(dir: &Path) -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    let src = dir.join("delay.c");
    let lib = dir.join("delay.so");
    std::fs::write(&src, DELAY_C).ok()?;
    let ok = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .arg("-ldl")
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no C compiler: the delays are left out");
    }
    ok.then_some(lib)
}

/// Runs this test again in a child process (`role` names what it does there).
fn child(test: &str, role: &str, env: &[(&str, &Path)], stderr: Stdio) -> std::process::Output {
    let dir = common::scratch(&format!("robust-{role}"));
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", test, "--nocapture", "--test-threads", "1"]).env("SPLICE_ROBUST_CHILD", role);
    if let Some(lib) = delay_hook(&dir.join("hook")) {
        cmd.env("LD_PRELOAD", lib);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdout(Stdio::piped()).stderr(stderr).output().unwrap()
}

/// Whether this process is the child for `role`. A child tells its parent about every panic on
/// standard output (its standard error may be the broken stream under test), so a failing child
/// says why in the parent's message.
fn is_child(role: &str) -> bool {
    let child = std::env::var("SPLICE_ROBUST_CHILD").is_ok_and(|r| r == role);
    if child {
        std::panic::set_hook(Box::new(|info| {
            use std::io::Write as _;
            let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
            let msg = info
                .payload()
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            let at = info.location().map(|l| l.to_string()).unwrap_or_default();
            let _ = writeln!(std::io::stdout(), "CHILD PANIC on {thread} at {at}: {msg}");
            let _ = std::io::stdout().flush();
        }));
    }
    child
}

/// Opening the picker never waits on the file system: while a mount does not answer (Linux: the
/// delay hook waits for a file the test makes), the picker is up and drawn and says "Loading…" for
/// the places. An interface that waited would come back only after the minute the hook waits.
#[test]
fn the_picker_never_waits_on_a_slow_mount() {
    const NAME: &str = "the_picker_never_waits_on_a_slow_mount";
    if !is_child("picker") {
        let answers = common::scratch("robust-picker-mount").join("answers");
        let slow = [("SPLICE_SLOW_DIR", Path::new("/mnt")), ("SPLICE_SLOW_UNTIL", &answers)];
        let out = child(NAME, "picker", &slow, Stdio::inherit());
        let stdout = String::from_utf8_lossy(&out.stdout);
        println!("{}", stdout.lines().filter(|l| l.contains("CHILD OK")).collect::<Vec<_>>().join("\n"));
        assert!(out.status.success() && stdout.contains("CHILD OK"), "{}\n{stdout}", out.status);
        return;
    }
    let dir = common::scratch("robust-picker-app");
    let delayed = std::env::var_os("LD_PRELOAD").is_some();
    // The window first: the picker gives a slow place up after a while.
    let mut h = harness(common::app(&dir), None, [1400.0, 900.0]);
    h.step();
    let asked = Instant::now();
    h.state_mut().open_file_dialog(Purpose::Open);
    for _ in 0..3 {
        h.step();
        let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the picker is open") };
        assert!(!delayed || b.places_loading().is_some(), "the picker is up while the mount does not answer");
    }
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(30), "the picker took {took:?}: the interface waited for the mount");
    if delayed {
        assert!(h.query_all_by_label_contains("Loading…").next().is_some(), "and says so");
    }
    // The mount answers.
    std::fs::write(std::env::var_os("SPLICE_SLOW_UNTIL").unwrap(), "").unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        h.step();
        let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the picker is open") };
        if b.places_loading().is_none() {
            assert!(b.places.iter().any(|p| p.label == "Home"), "the places came: {:?}", b.places);
            break;
        }
        assert!(Instant::now() < until, "the places never came");
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("CHILD OK (delayed {delayed})");
}

/// A worker's panic, with standard error broken (`/dev/full`) and a slow disk (every fsync
/// 0.9 s): the worker ends at once, the editor carries on, and the report is written by the
/// writer thread, with the home folder, the user name and the project's folders taken out.
#[test]
fn a_worker_panic_with_stderr_broken_is_reported_and_the_app_lives() {
    const NAME: &str = "a_worker_panic_with_stderr_broken_is_reported_and_the_app_lives";
    if !is_child("crash") {
        let base = common::scratch("robust-crash-home");
        let home = base.join("home").join("ReviewUser");
        std::fs::create_dir_all(&home).unwrap();
        #[cfg(unix)]
        let stderr = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null());
        #[cfg(not(unix))]
        let stderr = Stdio::null();
        let user = PathBuf::from("ReviewUser");
        let out = child(
            NAME,
            "crash",
            &[("HOME", &home), ("USERPROFILE", &home), ("USER", &user), ("USERNAME", &user)],
            stderr,
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        println!("{}", stdout.lines().filter(|l| l.contains("CHILD OK")).collect::<Vec<_>>().join("\n"));
        assert!(out.status.success() && stdout.contains("CHILD OK"), "{}\n{stdout}", out.status);
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let dir = common::scratch("robust-crash-app");
    let logs = dir.join("logs");
    splice_app::crashlog::init(&logs);
    splice_app::crashlog::install_panic_hook(logs.clone());
    let mut app = common::app(&dir);
    // The review's sequence: a failed Open of a project under the home folder, then a panic.
    let project = home.join("Private Films").join("SecretClient").join("ReviewUserCut.splice");
    app.pending.push(Command::Open(project));
    app.run_pending();
    // And an FFmpeg error naming its media, logged as the editor logs them.
    let media = home.join("Private Films").join("SecretClient").join("ReviewUserCut.mov");
    log::warn!("Error opening input file {}.", media.display());
    // A real FFmpeg open failure on a nested file:// address, in FFmpeg's own words (logged
    // before Splice knows the path, so only the report's own pass can take it out), then the
    // library's, and a relative path whose folders have spaces.
    let nested = home.join("Acme North America").join("SecretClient").join("ReviewCut.mov");
    let url = format!("file://{}", nested.display());
    match std::process::Command::new("ffmpeg").args(["-nostdin", "-v", "error", "-i", &url]).output() {
        Ok(o) => {
            let said = String::from_utf8_lossy(&o.stderr).into_owned();
            assert!(said.contains("ReviewCut.mov"), "FFmpeg names the file: {said}");
            for l in said.lines() {
                log::warn!("{l}");
            }
        }
        Err(e) => println!("no ffmpeg program to ask ({e}); the library's failure only"),
    }
    if let Err(e) = splice_media::VideoDecoder::open(&url, &splice_media::VideoOptions::default()) {
        log::warn!("{e}");
    }
    log::warn!("Could not import: Acme North America/clip.mov: not a media file");
    // The final check's case: a LUT folder that cannot be read (Unix: no permissions; Windows,
    // or as root: one that is not there), picked and browsed: the refusal is logged.
    let looks = home.join("looks");
    let restricted = looks.join("Restricted Client LUTs");
    std::fs::create_dir_all(&restricted).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&restricted, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let browsed = if std::fs::read_dir(&restricted).is_ok() {
        looks.join("Restricted Client LUTs 2")
    } else {
        restricted.clone()
    };
    app.pending.push(Command::BrowseLuts(browsed));
    app.run_pending();
    let t = Instant::now();
    let worker =
        std::thread::Builder::new().name("audio-probe".into()).spawn(|| panic!("fixture worker panic")).unwrap();
    assert!(worker.join().is_err());
    let ended = t.elapsed();
    assert!(ended < Duration::from_millis(400), "the worker took {ended:?} to end: the hook waited on the disk");
    let until = Instant::now() + Duration::from_secs(20);
    while splice_app::crashlog::reports_written() == 0 {
        assert!(Instant::now() < until, "the report was never written");
        std::thread::sleep(Duration::from_millis(20));
    }
    let report = std::fs::read_dir(&logs)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("crash-")))
        .expect("a crash report");
    let text = std::fs::read_to_string(&report).unwrap();
    for want in [
        "Thread: audio-probe",
        "Panic: fixture worker panic",
        "Last command: BrowseLuts",
        "<user>Cut.splice",
        "<user>Cut.mov",
    ] {
        assert!(text.contains(want), "{want:?} in:\n{text}");
    }
    assert!(text.contains("ReviewCut.mov") && text.contains("clip.mov"), "the file names stay:\n{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&restricted, std::fs::Permissions::from_mode(0o755));
    }
    assert!(text.contains("refused BrowseLuts(\"<folder>\")"), "the refusal is in the report, redacted:\n{text}");
    for leak in [
        "Restricted",
        "Client LUTs",
        "looks",
        "ReviewUser",
        "/home",
        "Private",
        "Films",
        "SecretClient",
        "Acme",
        "North America",
        "file:/",
        &home.display().to_string(),
    ] {
        assert!(!text.contains(leak), "{leak:?} left in the shareable report:\n{text}");
    }
    assert_eq!(splice_app::crashlog::pending_report(&logs), None, "a worker's panic is not offered as a crash");
    // The editor carries on.
    let rate = splice_model::FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "After".into(), width: 1280, height: 720, rate }).unwrap();
    println!("CHILD OK (worker ended in {ended:?})");
}

/// A panic caught on the editor's own thread (the render library's `catch_panic`, as a bad
/// frame is), with every fsync taking 0.9 s: the call returns at once, the report is written by
/// the writer thread, and it is not offered as a crash.
#[test]
fn a_caught_panic_on_the_editor_thread_never_waits_on_the_disk() {
    const NAME: &str = "a_caught_panic_on_the_editor_thread_never_waits_on_the_disk";
    if !is_child("caught") {
        let out = child(NAME, "caught", &[], Stdio::null());
        let stdout = String::from_utf8_lossy(&out.stdout);
        println!("{}", stdout.lines().filter(|l| l.contains("CHILD OK")).collect::<Vec<_>>().join("\n"));
        assert!(out.status.success() && stdout.contains("CHILD OK"), "{}\n{stdout}", out.status);
        return;
    }
    let dir = common::scratch("robust-caught-app");
    let logs = dir.join("logs");
    splice_app::crashlog::init(&logs);
    // This thread is the editor's: the hook is installed from it.
    splice_app::crashlog::install_panic_hook(logs.clone());
    // (The first backtrace of a process reads its debug information, which is not what is timed.)
    println!("{} bytes", std::backtrace::Backtrace::force_capture().to_string().len());
    let t = Instant::now();
    let r: Result<(), splice_render::Error> = splice_render::catch_panic(|| panic!("a bad frame"));
    let took = t.elapsed();
    assert!(r.is_err());
    // One fsync is 0.9 s: less than that did not wait for any.
    assert!(took < Duration::from_millis(900), "the caught panic took {took:?}: the hook waited on the disk");
    println!("the caught panic took {took:?}");
    let until = Instant::now() + Duration::from_secs(20);
    while splice_app::crashlog::reports_written() == 0 {
        assert!(Instant::now() < until, "the report was never written");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(splice_app::crashlog::pending_report(&logs), None, "a caught panic is not offered as a crash");
    println!("CHILD OK (caught panic returned in {took:?})");
}

/// Windows CI's race: the browser's first folder (the home folder, slow to list) answered while
/// a path was being typed in the Folder box, and the answer replaced the typed text, so Enter
/// went back home and Open had nothing to open. Here the home folder does not answer until the
/// path is typed (Linux: the delay hook waits for a file the test makes), and the project opens.
/// The browser itself gives a folder up after 10 s, so nothing slow happens in between: the
/// window is drawn before the browser opens, and this child's fsyncs are not delayed.
#[test]
fn a_slow_folder_answering_while_a_path_is_typed_does_not_take_the_text() {
    const NAME: &str = "a_slow_folder_answering_while_a_path_is_typed_does_not_take_the_text";
    let base = common::scratch("robust-typing-home");
    let home = base.join("home");
    if !is_child("typing") {
        std::fs::create_dir_all(&home).unwrap();
        let out = child(
            NAME,
            "typing",
            &[
                ("HOME", &home),
                ("USERPROFILE", &home),
                ("SPLICE_SLOW_DIR", &home),
                ("SPLICE_SLOW_UNTIL", &base.join("typed")),
            ],
            Stdio::inherit(),
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        println!("{}", stdout.lines().filter(|l| l.contains("CHILD OK")).collect::<Vec<_>>().join("\n"));
        assert!(out.status.success() && stdout.contains("CHILD OK"), "{}\n{stdout}", out.status);
        return;
    }
    let dir = common::scratch("robust-typing-app");
    let project = dir.join("start.splice");
    let mut d = splice_app::document::Document::new("Typed", 1280, 720, splice_model::FrameRate::whole(25).unwrap());
    d.save(Some(&project)).unwrap();
    let mut h = harness(common::app(&dir), None, [1400.0, 900.0]);
    h.step();
    h.step();
    // Nothing to start in but the home folder.
    h.state_mut().open_file_dialog(Purpose::Open);
    h.step();
    h.step();
    let delayed = std::env::var_os("LD_PRELOAD").is_some();
    // Typed while the home folder is still being read.
    h.get_by_label("Folder").click();
    h.step();
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, &project.to_string_lossy());
    if delayed {
        let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the browser is open") };
        assert!(b.loading().is_some(), "the home folder is still being read while the path is typed");
    }
    // The home folder answers.
    std::fs::write(std::env::var_os("SPLICE_SLOW_UNTIL").unwrap(), "").unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        h.step();
        let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the browser is open") };
        if b.loading().is_none() {
            assert_eq!(b.dir_text, project.to_string_lossy(), "the typed path is still in the Folder box");
            break;
        }
        assert!(Instant::now() < until, "the home folder never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    press(&mut h, Modifiers::NONE, Key::Enter);
    browser_listed(&mut h);
    h.get_by_label("Open").click();
    h.step();
    h.step();
    assert_eq!(h.state().doc.path.as_deref(), Some(project.as_path()), "the typed project opened");
    println!("CHILD OK (delayed {delayed})");
}
