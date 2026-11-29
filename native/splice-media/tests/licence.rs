//! The FFmpeg libraries linked into the process are an LGPL build where it matters.
//!
//! CI sets `SPLICE_REQUIRE_LGPL_FFMPEG=1` for the builds it ships (Windows and Linux use pinned
//! LGPL shared builds). A developer machine may link a distribution's GPL-enabled FFmpeg; the
//! test then only reports what it found.

#[test]
fn linked_ffmpeg_is_lgpl_when_required() {
    splice_media::init();
    let info = splice_media::library_info();
    eprintln!("avcodec {} licence {:?}", info.avcodec_version, info.avcodec_license);
    eprintln!("configuration: {}", info.configuration);
    if std::env::var_os("SPLICE_REQUIRE_LGPL_FFMPEG").is_some() {
        assert!(info.avcodec_license.contains("LGPL"), "linked FFmpeg is {}", info.avcodec_license);
        for flag in ["--enable-gpl", "--enable-nonfree"] {
            assert!(!info.configuration.contains(flag), "linked FFmpeg was configured with {flag}");
        }
    }
}
