//! Where a media item's file is (`MediaRoots`): linked originals through the link-in-place
//! registry, managed and bundled media, proxies never turned over, recorded paths as a fallback.
//! The reference's own tests of this run through its server (tests/test_interchange_linked.py).

use std::fs;

use serde_json::json;
use splice_interchange::media::{MediaRoots, map_path};

#[test]
fn media_urls_resolve_to_the_originals_never_a_proxy() {
    let base = std::env::temp_dir().join(format!("splice-interchange-media-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (data, app) = (base.join("data"), base.join("app"));
    let (media, assets, outside) = (data.join("media"), app.join("assets"), base.join("cards"));
    for dir in [&media.join("import1"), &media.join("proxy1"), &assets, &outside] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(media.join("import1/a.mov"), b"a").unwrap();
    fs::write(media.join("proxy1/edit.mp4"), b"p").unwrap();
    fs::write(media.join("proxy1/.splice-derived"), b"").unwrap();
    fs::write(assets.join("ridge.mp4"), b"r").unwrap();
    let original = outside.join("A001 C001.mov");
    fs::write(&original, b"camera").unwrap();
    let meta = fs::metadata(&original).unwrap();
    let mtime = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i64;
    let id = "0123456789abcdef0123456789abcdef";
    let gone = "fedcba9876543210fedcba9876543210";
    fs::write(
        data.join("linked-media.json"),
        json!({"version": 1, "links": {
            id: {"path": original.to_string_lossy(), "name": "A001 C001.mov", "size": meta.len(), "mtimeNs": mtime},
            gone: {"path": "/nowhere/B.mov", "name": "B.mov", "size": 1, "mtimeNs": 1}}})
        .to_string(),
    )
    .unwrap();
    let roots = MediaRoots { media_root: Some(media.clone()), app_root: Some(app.clone()) };

    let linked = roots.reference(&json!({"src": format!("/media/linked/{id}/A001%20C001.mov")}));
    assert_eq!((linked.kind, linked.path.as_deref()), ("linked", Some(original.to_string_lossy().as_ref())));
    assert!(linked.local.is_some() && linked.note.is_none());

    let offline = roots.reference(&json!({"src": format!("/media/linked/{gone}/B.mov")}));
    assert_eq!((offline.kind, offline.path.as_deref()), ("linked", Some("/nowhere/B.mov")));
    assert!(offline.local.is_none() && offline.note.unwrap().contains("offline"));

    let managed = roots.reference(&json!({"src": "/media/import1/a.mov"}));
    assert_eq!(managed.kind, "managed");
    let bundled = roots.reference(&json!({"src": "assets/ridge.mp4"}));
    assert_eq!(bundled.kind, "bundled");

    // a proxy is skipped for the original behind it, and alone it names nothing
    let behind = roots.reference(&json!({"src": "/media/proxy1/edit.mp4", "originalSrc": "/media/import1/a.mov"}));
    assert_eq!(behind.kind, "managed");
    let alone = roots.reference(&json!({"src": "/media/proxy1/edit.mp4"}));
    assert_eq!(alone.kind, "none");
    assert!(alone.note.unwrap().contains("proxies are never turned over"));

    // escapes from the media folder and unknown URLs fall back to the recorded path
    let escape = roots.reference(&json!({"src": "/media/../../etc/passwd", "sourcePath": "/cards/x.mov"}));
    assert_eq!((escape.kind, escape.path.as_deref()), ("external", Some("/cards/x.mov")));
    let renamed = roots.reference(&json!({"src": format!("/media/linked/{id}/other.mov")}));
    assert_eq!(renamed.kind, "none");

    // (as the reference's `_playable`, a drive-letter path is never resolved, so on Windows none is)
    #[cfg(unix)]
    assert_eq!(roots.playable(&media.join("import1/a.mov").to_string_lossy()), "/media/import1/a.mov");
    assert_eq!(roots.playable(&original.to_string_lossy()), "");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn path_mapping_takes_the_longest_folder() {
    let rules =
        vec![("/Volumes".to_string(), "X:\\".to_string()), ("/Volumes/CARD".to_string(), "\\\\nas\\cards".to_string())];
    assert_eq!(map_path("/Volumes/CARD/A/b.mov", &rules), ("\\\\nas\\cards\\A\\b.mov".to_string(), Some(1)));
    assert_eq!(map_path("/Volumes/other/b.mov", &rules), ("X:\\other\\b.mov".to_string(), Some(0)));
    assert_eq!(map_path("/home/b.mov", &rules), ("/home/b.mov".to_string(), None));
}

/// Media URLs as the reference writes them (`interchange/xmeml.py` `pathurl`, `interchange/media.py`
/// `file_url`; the expected strings were produced by those functions): FCP 7 XML writes a Windows
/// drive as `file://localhost/C%3a/...`, FCPXML and OTIO as `file:///C:/...`; UNC shares keep their
/// host; spaces, parentheses, `%` and `#` are percent-encoded on every platform's path.
#[test]
fn media_urls_match_the_reference_for_drives_unc_and_spaces() {
    let cases: [(&str, &str, &str); 5] = [
        (
            r"C:\Users\runneradmin\AppData\Local\Temp\interchange_dng\A001_000001.dng",
            "file://localhost/C%3a/Users/runneradmin/AppData/Local/Temp/interchange_dng/A001_000001.dng",
            "file:///C:/Users/runneradmin/AppData/Local/Temp/interchange_dng/A001_000001.dng",
        ),
        (
            r"D:\Card A (x86)\A001 C002.braw",
            "file://localhost/D%3a/Card%20A%20%28x86%29/A001%20C002.braw",
            "file:///D:/Card%20A%20%28x86%29/A001%20C002.braw",
        ),
        (
            r"\\server\share\Raw Media\A001_000001.dng",
            "file://server/share/Raw%20Media/A001_000001.dng",
            "file://server/share/Raw%20Media/A001_000001.dng",
        ),
        (
            "C:/Media/50% grey/#1.dng",
            "file://localhost/C%3a/Media/50%25%20grey/%231.dng",
            "file:///C:/Media/50%25%20grey/%231.dng",
        ),
        (
            "/Volumes/Card A/A001_000001.dng",
            "file://localhost/Volumes/Card%20A/A001_000001.dng",
            "file:///Volumes/Card%20A/A001_000001.dng",
        ),
    ];
    for (path, fcp7, url) in cases {
        assert_eq!(splice_interchange::xmeml::pathurl(path), fcp7, "{path}");
        assert_eq!(splice_interchange::media::file_url(path).unwrap(), url, "{path}");
        // And back.
        assert_eq!(splice_interchange::media::path_from_url(url).unwrap().replace('/', "\\"), path.replace('/', "\\"));
    }
}
