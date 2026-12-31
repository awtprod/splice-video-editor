//! CI requires all five loaded libraries to report LGPL version 2.1 or later,
//! with matching configurations and no GPL, version3 or nonfree flag. Local
//! replacements can run and inspect the same report with splice-player --info.

#[test]
fn linked_ffmpeg_is_lgpl_when_required() {
    splice_media::init();
    let info = splice_media::library_info();
    for lib in &info.libraries {
        eprintln!("{} {} licence {:?}", lib.name, lib.version, lib.license);
    }
    eprintln!("configuration: {}", info.libraries[0].configuration);
    let violations = info.lgpl_violations();
    eprintln!("violations: {violations:?}");
    if std::env::var_os("SPLICE_REQUIRE_LGPL_FFMPEG").is_some() {
        assert!(violations.is_empty(), "linked FFmpeg is not one LGPL 2.1 build: {violations:?}");
    }
}

/// Every program and test of this build finds its FFmpeg in `FFMPEG_DIR` and none in the system's
/// folders, whatever is installed there (Cargo has built them all before the first test runs).
#[cfg(target_os = "linux")]
#[test]
fn every_program_links_the_ffmpeg_it_was_given() {
    let Some(ffmpeg) = std::env::var_os("FFMPEG_DIR") else {
        eprintln!("FFMPEG_DIR is not set: the system's FFmpeg is the one meant");
        return;
    };
    let target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let exe = std::env::current_exe().unwrap();
    let profile = exe.strip_prefix(target).unwrap().components().next().unwrap();
    let out = std::process::Command::new("python3")
        .arg("-B")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../ci/check_ffmpeg_licence.py"))
        .arg("--built")
        .arg(target.join(profile))
        .arg(std::path::Path::new(&ffmpeg).join("lib"))
        .output()
        .unwrap_or_else(|e| panic!("this test runs ci/check_ffmpeg_licence.py with python3, which did not start: {e}"));
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    eprintln!("{said}");
    assert!(
        out.status.success(),
        "a program links another FFmpeg than FFMPEG_DIR's. If an earlier build left it there, delete the files named \
         (or run `cargo clean`): {said}"
    );
}
