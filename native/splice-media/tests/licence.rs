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
