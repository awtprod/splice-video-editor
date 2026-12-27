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

/// Windows: the managed folder's own files are found by their drive paths, in the spellings a
/// project or an EDL may hold (other slashes and letter case, the verbatim form), and a path out
/// of the folder, or a share, is not.
#[cfg(windows)]
#[test]
fn drive_paths_inside_the_media_folder_are_found_on_windows() {
    let base = std::env::temp_dir().join(format!("splice-interchange-drive-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let media = base.join("media");
    fs::create_dir_all(media.join("import1")).unwrap();
    fs::write(media.join("import1/a b.mov"), b"a").unwrap();
    fs::write(base.join("outside.mov"), b"o").unwrap();
    let roots = MediaRoots { media_root: Some(media.clone()), app_root: None };
    let path = media.join("import1").join("a b.mov").to_string_lossy().into_owned();
    assert!(path.contains(':'), "a drive path: {path}");
    let want = "/media/import1/a%20b.mov";
    assert_eq!(roots.playable(&path), want);
    assert_eq!(roots.playable(&path.replace('\\', "/")), want);
    assert_eq!(roots.playable(&path.to_uppercase()), want);
    assert_eq!(roots.playable(&format!(r"\\?\{path}")), want);
    assert_eq!(roots.playable(&media.join("..").join("outside.mov").to_string_lossy()), "");
    assert_eq!(roots.playable(&base.join("outside.mov").to_string_lossy()), "");
    assert_eq!(roots.playable(r"\\server\share\media\import1\a b.mov"), "");
    let _ = fs::remove_dir_all(&base);
}

/// Windows: an EDL's `SOURCE FILE` on a drive is a local file that is probed; a share is not.
#[cfg(windows)]
#[test]
fn an_edl_source_on_a_drive_is_probed_on_windows() {
    use splice_interchange::api::{self, Env};
    use splice_interchange::media::{Probe, Prober};
    use std::path::Path;
    use std::sync::Mutex;

    struct Spy(Mutex<Vec<String>>);
    impl Prober for Spy {
        fn probe(&self, path: &Path, _timeout: f64) -> Result<Probe, String> {
            self.0.lock().unwrap().push(path.to_string_lossy().into_owned());
            Ok(Probe { has_video: true, timecode: Some("01:00:00:00".into()), ..Probe::default() })
        }
    }
    let dir = std::env::temp_dir().join(format!("splice-interchange-edl-drive-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.mov");
    fs::write(&clip, b"x").unwrap();
    let edl = |source: &str| {
        format!(
            "TITLE: T\nFCM: NON-DROP FRAME\n\n001  AX       V     C        01:00:00:00 01:00:02:00 01:00:00:00 01:00:02:00\n\
             * FROM CLIP NAME: clip.mov\n* SOURCE FILE: {source}\n"
        )
    };
    let roots = MediaRoots::default();
    let probed = |source: &str| {
        let spy = Spy(Mutex::new(Vec::new()));
        let env = Env { roots: &roots, prober: &spy, written: None };
        api::import_timeline("t.edl", &edl(source), &json!({"fps": 25}), &env).unwrap();
        let seen = spy.0.lock().unwrap().len();
        seen
    };
    assert_eq!(probed(&clip.to_string_lossy()), 1);
    assert_eq!(probed(&format!(r"\\?\{}", clip.display())), 1);
    assert_eq!(probed(r"\\server\share\clip.mov"), 0);
    let _ = fs::remove_dir_all(&dir);
}
