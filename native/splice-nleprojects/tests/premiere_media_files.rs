//! New media in a Premiere save: how a movie file is read (only its index, never its pictures),
//! how hostile files are refused, and how the desktop editor's own file paths are taken
//! (where the web server and the command line keep to their `/media/` and `/assets/` URLs).

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use splice_nleprojects::cli::{LocalFiles, Roots};
use splice_nleprojects::premiere::build::probe_movie;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project, save_project_in};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)).expect("fixture")
}

/// A 1 s H.264 movie at 23.976 fps, with the timecode track `start` when given.
fn movie(dir: &Path, name: &str, start: Option<&str>) -> PathBuf {
    let path = dir.join(name);
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24000/1001:d=1"];
    if let Some(start) = start {
        args.extend(["-timecode", start]);
    }
    args.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", path.to_str().unwrap()]);
    splice_testmedia::ffmpeg(&args);
    path
}

/// The top-level boxes of an MP4 file: kind and whole bytes.
fn top_boxes(d: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= d.len() {
        let size = u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        out.push((d[at + 4..at + 8].try_into().unwrap(), d[at..at + size].to_vec()));
        at += size;
    }
    out
}

fn with_moov(dir: &Path, name: &str, moov: &[u8]) -> PathBuf {
    let path = dir.join(name);
    let mut d = Vec::new();
    d.extend_from_slice(&[0, 0, 0, 16, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm', 0, 0, 0, 0]);
    d.extend_from_slice(&(moov.len() as u32 + 8).to_be_bytes());
    d.extend_from_slice(b"moov");
    d.extend_from_slice(moov);
    std::fs::write(&path, d).unwrap();
    path
}

fn peak_memory_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|l| l.strip_prefix("VmHWM:")?.trim().strip_suffix("kB")?.trim().parse().ok())
}

/// A movie of many gigabytes with its index at the end is read as fast as a small one: the
/// pictures are skipped, not read.
#[test]
fn a_movie_of_many_gigabytes_is_read_by_its_index_alone() {
    let dir = splice_testmedia::scratch("media-files-sparse");
    let small = movie(&dir, "small.mp4", None);
    let bytes = std::fs::read(&small).unwrap();
    let boxes = top_boxes(&bytes);
    let ftyp = &boxes.iter().find(|b| &b.0 == b"ftyp").unwrap().1;
    let moov = &boxes.iter().find(|b| &b.0 == b"moov").unwrap().1;
    let big = dir.join("big.mp4");
    const GIB: u64 = 1 << 30;
    let pictures = 5 * GIB;
    {
        let mut f = std::fs::File::create(&big).unwrap();
        f.write_all(ftyp).unwrap();
        // One `mdat` with a 64-bit size, its 5 GiB never written (a sparse file).
        f.write_all(&1u32.to_be_bytes()).unwrap();
        f.write_all(b"mdat").unwrap();
        f.write_all(&(pictures + 16).to_be_bytes()).unwrap();
        f.seek(SeekFrom::Current(pictures as i64)).unwrap();
        f.write_all(moov).unwrap();
    }
    let before = peak_memory_kib();
    let started = std::time::Instant::now();
    let found = probe_movie(&big).expect("reads");
    let took = started.elapsed();
    assert_eq!(format!("{found:?}"), format!("{:?}", probe_movie(&small).unwrap()));
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    if let (Some(before), Some(after)) = (before, peak_memory_kib()) {
        assert!(after < before + (256 << 10), "the peak memory grew from {before} to {after} kiB");
    }
}

/// An index beyond what is read is refused, saying so.
#[test]
fn a_movie_index_over_the_cap_is_refused() {
    let dir = splice_testmedia::scratch("media-files-cap");
    let path = dir.join("huge-index.mov");
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(&[0, 0, 0, 16, b'f', b't', b'y', b'p', b'q', b't', b' ', b' ', 0, 0, 0, 0]).unwrap();
    f.write_all(&1u32.to_be_bytes()).unwrap();
    f.write_all(b"moov").unwrap();
    f.write_all(&((300u64 << 20) + 16).to_be_bytes()).unwrap();
    f.set_len(300 << 20).unwrap();
    f.set_len((300 << 20) + 64).unwrap();
    drop(f);
    let e = probe_movie(&path).expect_err("refused").message;
    assert!(e.contains("256 MiB"), "{e}");
}

/// Hostile boxes and numbers are errors, never a panic or a wrap.
#[test]
fn hostile_boxes_and_counts_are_refused() {
    let dir = splice_testmedia::scratch("media-files-hostile");
    let ext = |kind: &[u8; 4], size: u64| {
        let mut b = 1u32.to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(&size.to_be_bytes());
        b
    };
    let plain = |kind: &[u8; 4], size: u32| {
        let mut b = size.to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b
    };
    // Inside the index: a 64-bit size that wraps, one under the header, one past the end.
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("wrapping size", [plain(b"free", 8), ext(b"trak", u64::MAX)].concat()),
        ("size under an extended header", ext(b"trak", 12)),
        ("size under a header", plain(b"trak", 4)),
        ("past the end", plain(b"trak", 4000)),
        ("an empty index", Vec::new()),
    ];
    for (what, moov) in cases {
        let path = with_moov(&dir, "hostile.mov", &moov);
        assert!(probe_movie(&path).is_err(), "{what}");
    }
    // At the top: a 64-bit box that wraps.
    let path = dir.join("top.mov");
    std::fs::write(&path, [plain(b"ftyp", 8), ext(b"free", u64::MAX)].concat()).unwrap();
    assert!(probe_movie(&path).is_err());
    // A real index with hostile numbers: more frames than a movie can hold, and a timecode
    // sample that is not in the file.
    let real = movie(&dir, "real.mov", Some("00:00:10:00"));
    let good = std::fs::read(&real).unwrap();
    let found = probe_movie(&real).expect("reads");
    assert_eq!(found.start_ticks, 240 * found.frame_rate, "the timecode sample is read from the file");
    let patch = |tag: &[u8], at: usize, value: u32, name: &str| {
        let mut d = good.clone();
        let mut n = 0;
        for i in 0..d.len().saturating_sub(tag.len() + at + 4) {
            if &d[i..i + tag.len()] == tag {
                d[i + at..i + at + 4].copy_from_slice(&value.to_be_bytes());
                n += 1;
            }
        }
        assert!(n > 0, "{tag:?}");
        let path = dir.join(name);
        std::fs::write(&path, d).unwrap();
        path
    };
    // `stsz`: version and flags, the common size, then the count of samples.
    let many = patch(b"stsz", 12, u32::MAX, "many.mov");
    let e = probe_movie(&many).expect_err("too long").message;
    assert!(e.contains("longer than Premiere"), "{e}");
    // `stco`: version and flags, the count, then each chunk's place.
    let far = patch(b"stco", 12, u32::MAX - 8, "far.mov");
    assert!(probe_movie(&far).is_err());
}

fn media_item(name: &str, path: &str) -> Value {
    json!({"id": "new", "name": name, "src": path, "path": path, "type": "video", "duration": 1})
}

fn files(base: Option<&str>) -> LocalFiles {
    LocalFiles { base: base.map(PathBuf::from), project_dir: None }
}

fn map(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// The file's own path is the file: no decoding, no cut at `?` or `#`, a Linux `/media/` path
/// is an ordinary one, and an attached proxy is never the file.
#[test]
fn a_media_items_own_path_is_the_file() {
    let dir = splice_testmedia::scratch("media-files-names");
    // (Windows takes no `?` in a name.)
    let inner = if cfg!(windows) { "a b %41 #x é" } else { "a b %41 #x ?y é" };
    let folder = dir.join(inner);
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("100%.mp4");
    std::fs::write(&file, b"x").unwrap();
    let item = map(media_item("clip", file.to_str().unwrap()));
    assert_eq!(files(None).file(&item).unwrap(), file);
    // Relative to the project's folder.
    let relative = map(media_item("clip", &format!("{inner}/100%.mp4")));
    assert_eq!(files(Some(dir.to_str().unwrap())).file(&relative).unwrap(), file);
    let e = files(None).file(&relative).unwrap_err().message;
    assert!(e.contains("\"clip\"") && e.contains("100%.mp4"), "{e}");
    // `file://` and a verbatim prefix go; a Linux `/media/` path stays.
    let url = map(media_item("clip", &format!("file://{}", file.display())));
    assert_eq!(files(None).file(&url).unwrap(), file);
    let plain = if cfg!(windows) { r"C:\x\a.mp4" } else { r"/b/C:\x\a.mp4" };
    assert_eq!(files(Some("/b")).path_of(r"\\?\C:\x\a.mp4").unwrap(), PathBuf::from(plain));
    let gone = if cfg!(windows) {
        r"C:\media\usb-stick-that-is-not-here\a.mp4"
    } else {
        "/media/usb-stick-that-is-not-here/a.mp4"
    };
    let usb = map(media_item("usb clip", gone));
    let e = files(None).file(&usb).unwrap_err().message;
    assert!(e.contains("\"usb clip\"") && e.contains("is missing") && !e.contains("uploaded"), "{e}");
    // The proxy a project came with: the original is the file, also when it is missing.
    let mut proxied = media_item("clip", "/proxies/p.mp4");
    proxied["originalSrc"] = json!(file.to_str().unwrap());
    proxied["path"] = json!(file.to_str().unwrap());
    assert_eq!(files(None).file(&map(proxied.clone())).unwrap(), file);
    proxied["originalSrc"] = json!(folder.join("gone.mp4").to_str().unwrap());
    proxied["path"] = json!(folder.join("gone.mp4").to_str().unwrap());
    let e = files(None).file(&map(proxied)).unwrap_err().message;
    assert!(e.contains("gone.mp4") && e.contains("is missing"), "{e}");
}

fn original() -> Value {
    open_project(&fixture("13_track_mute.prproj"), 0, &OpenOptions::default()).unwrap()
}

/// What the web server and the command line take is unchanged: only their roots' URLs.
#[test]
fn the_web_server_and_the_command_line_keep_to_their_roots() {
    let dir = splice_testmedia::scratch("media-files-roots");
    let file = movie(&dir, "clip.mp4", None);
    let mut p = original();
    p["premiereOriginal"] = json!(base64_of(&fixture("13_track_mute.prproj")));
    p["media"].as_array_mut().unwrap().push(media_item("clip", file.to_str().unwrap()));
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let e = save_project(&p, &roots).unwrap_err().message;
    assert!(e.contains("uploaded file or bundled asset"), "{e}");
    // The same item by the desktop's own way reaches the file (and is not refused for its name).
    save_project_in(&p, &roots, Some(&files(None))).unwrap_or_else(|e| panic!("{e}"));
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A media item Premiere has, found by its own id, is not a relink while it names the same file
/// (another spelling of it, or offline), and is one when it names another. (One a clip uses is
/// refused earlier, as "another source for a clip", also for another spelling.)
#[test]
fn a_relink_of_media_premiere_has_is_refused_by_name() {
    let dir = splice_testmedia::scratch("media-files-relink");
    let other = movie(&dir, "other.mp4", None);
    let raw = fixture("68_rate_override.prproj");
    let mut p = open_project(&raw, 0, &OpenOptions::default()).unwrap();
    p["premiereOriginal"] = json!(base64_of(&raw));
    let local = files(Some(dir.to_str().unwrap()));
    let saved = |p: &Value| save_project_in(p, &Roots::default(), Some(&local)).map_err(|e| e.message);
    saved(&p).expect("untouched, though its files are offline");
    let used: Vec<&str> = p["clips"].as_array().unwrap().iter().filter_map(|c| c["mediaId"].as_str()).collect();
    let item = p["media"]
        .as_array()
        .unwrap()
        .iter()
        .position(|m| m["path"].is_string() && !used.contains(&m["id"].as_str().unwrap()))
        .expect("a file no clip uses");
    let old = p["media"][item]["path"].as_str().unwrap().to_string();
    // Another spelling of the same file.
    let mut respelt = p.clone();
    respelt["media"][item]["path"] = json!(old.replace('\\', "/").to_lowercase());
    respelt["media"][item]["src"] = json!("");
    saved(&respelt).unwrap_or_else(|e| panic!("another spelling is not a relink: {e}"));
    // Another file.
    let mut relinked = p.clone();
    relinked["media"][item]["path"] = json!(other.to_str().unwrap());
    relinked["media"][item]["src"] = json!(other.to_str().unwrap());
    let e = saved(&relinked).unwrap_err();
    let name = p["media"][item]["name"].as_str().unwrap();
    assert!(e.contains("Media relinked to another file") && e.contains(name), "{e}");
    // Not in the web server's way either: its roots take `/media/` URLs, and this is a path.
    assert!(save_project(&relinked, &Roots::default()).is_err());
}

/// A Premiere item that has no file of its own (a generator) is not given one, quietly.
#[test]
fn a_file_given_to_an_item_without_one_is_a_relink() {
    let dir = splice_testmedia::scratch("media-files-generator");
    let other = movie(&dir, "other.mp4", None);
    let raw = fixture("34_generators.prproj");
    let mut p = open_project(&raw, 0, &OpenOptions::default()).unwrap();
    p["premiereOriginal"] = json!(base64_of(&raw));
    let at = p["media"].as_array().unwrap().iter().position(|m| m["premiereItemUID"].is_string()).expect("native");
    save_project(&p, &Roots::default()).expect("untouched");
    for local in [None, Some(files(None))] {
        let mut given = p.clone();
        given["media"][at]["src"] = json!(other.to_str().unwrap());
        let e = match &local {
            Some(l) => save_project_in(&given, &Roots::default(), Some(l)),
            None => save_project(&given, &Roots::default()),
        }
        .unwrap_err()
        .message;
        assert!(e.contains("Media relinked to another file"), "{e}");
    }
}

/// A `%` before a letter that is more than one byte is only a `%` (it once cut the letter in two
/// and panicked), and `%41` is still `A`.
#[test]
fn a_percent_before_a_wide_letter_is_not_a_cut_in_it() {
    let dir = splice_testmedia::scratch("media-files-percent");
    for name in ["100%é.mp4", "€%€.mp4", "A.mp4", "50%.mp4", "%"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let roots = Roots { media: Some(dir.clone()), assets: None };
    for (src, name) in [
        ("/media/100%é.mp4", "100%é.mp4"),
        ("/media/€%€.mp4", "€%€.mp4"),
        ("/media/%41.mp4", "A.mp4"),
        ("/media/50%", "50%.mp4"),
    ] {
        let found = roots.media_path(src);
        if name == "50%.mp4" {
            assert!(found.is_err(), "{src}");
        } else {
            assert_eq!(found.unwrap().file_name().unwrap(), name, "{src}");
        }
    }
    assert!(roots.media_path("/media/%").is_ok());
}

/// A file that is in the way but cannot be looked at is not replaced as if it were not there.
#[test]
fn a_destination_that_cannot_be_inspected_is_refused() {
    use splice_nleprojects::cli::{Output, write_output};
    let dir = splice_testmedia::scratch("media-files-inspect");
    let check = |_: &[u8]| Ok(());
    let write = |dest: &Path| write_output(dest, b"<?xml?>", &[], Output::Premiere, &check);
    // A link that leads to itself: it cannot be followed to see what it is.
    #[cfg(unix)]
    {
        let looped = dir.join("loop.prproj");
        std::os::unix::fs::symlink(&looped, &looped).unwrap();
        let e = write(&looped).unwrap_err().message;
        assert!(e.contains("cannot be inspected") && e.contains("loop.prproj"), "{e}");
        assert!(std::fs::symlink_metadata(&looped).unwrap().file_type().is_symlink(), "left as it was");
        // A file nobody may read.
        use std::os::unix::fs::PermissionsExt;
        let locked = dir.join("locked.prproj");
        std::fs::write(&locked, b"PK keep me").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&locked).is_err() {
            let e = write(&locked).unwrap_err().message;
            assert!(e.contains("cannot be read") && e.contains("locked.prproj"), "{e}");
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read(&locked).unwrap(), b"PK keep me");
    }
    // Control: a new file is written.
    write(&dir.join("new.prproj")).unwrap();
}

/// A camera movie with several sound streams is refused by name: only one could be written, and
/// which of them is the programme's sound is not known.
#[test]
fn a_movie_with_several_sound_streams_is_refused() {
    let dir = splice_testmedia::scratch("media-files-streams");
    let make = |name: &str, streams: usize| {
        let path = dir.join(name);
        let picture = "testsrc2=s=320x180:r=24000/1001:d=1";
        let mut args = vec!["-f", "lavfi", "-i", picture];
        args.extend(["-f", "lavfi", "-i", "sine=440:d=1", "-f", "lavfi", "-i", "sine=880:d=1", "-map", "0:v"]);
        args.extend(["-map", "1:a", "-map", "2:a"].into_iter().take(streams * 2));
        args.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", path.to_str().unwrap()]);
        splice_testmedia::ffmpeg(&args);
        path
    };
    assert!(probe_movie(&make("one.mov", 1)).unwrap().audio.is_some());
    let e = probe_movie(&make("two.mov", 2)).expect_err("refused").message;
    assert!(e.contains("several sound streams"), "{e}");
}
