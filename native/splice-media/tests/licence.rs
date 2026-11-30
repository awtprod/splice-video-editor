//! The FFmpeg libraries linked into the process are one LGPL build where it matters.
//!
//! CI sets `SPLICE_REQUIRE_LGPL_FFMPEG=1` for the builds it ships (Windows and Linux use pinned
//! LGPL shared builds). A developer machine may link a distribution's GPL-enabled FFmpeg; the
//! test then only reports what it found.
//!
//! Every loaded library is checked (libavcodec, libavformat, libavutil, libswscale,
//! libswresample), and they must all come from the same build: a mixed set (LGPL libavcodec
//! beside a system GPL libavformat) fails. CI also runs `native/ci/check_ffmpeg_licence.py`
//! over the library files themselves, a second guard that does not go through this code.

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
        assert!(violations.is_empty(), "linked FFmpeg is not one LGPL build: {violations:?}");
    }
}
