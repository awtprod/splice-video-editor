//! The binary never damages what it reads or replaces: an output that is an input (by any path)
//! is refused, Resolve libraries are never written, and a refused or failed save leaves an existing
//! destination byte for byte as it was.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_splice-nleprojects")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nle-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(exe())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn library(dir: &Path) -> PathBuf {
    let db = dir.join("Project.db");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/sample-library.db"), &db).unwrap();
    db
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn import_never_writes_over_its_input_by_any_path() {
    let dir = scratch("alias");
    let db = library(&dir);
    let original = std::fs::read(&db).unwrap();
    let dotted = dir.join("sub").join("..").join("Project.db");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let hard = dir.join("hard.json");
    std::fs::hard_link(&db, &hard).unwrap();
    let mut aliases = vec![db.clone(), dotted, hard];
    #[cfg(unix)]
    {
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&db, &link).unwrap();
        aliases.push(link);
    }
    #[cfg(windows)]
    aliases.push(PathBuf::from(s(&db).to_uppercase()));
    for out in &aliases {
        let r = run(&["import", s(&db), s(out)], b"");
        assert_eq!(r.status.code(), Some(1), "{}: {}", out.display(), String::from_utf8_lossy(&r.stderr));
        assert!(String::from_utf8_lossy(&r.stderr).contains("input file"), "{}", String::from_utf8_lossy(&r.stderr));
        assert_eq!(std::fs::read(&db).unwrap(), original, "{}", out.display());
    }
    let mut expected = vec!["Project.db", "hard.json", "sub"];
    if cfg!(unix) {
        expected.insert(2, "link.json");
    }
    assert_eq!(files(&dir), expected);
    // A separate output is written, and is the native project.
    let out = dir.join("out.splice.json");
    let r = run(&["import", s(&db), s(&out)], b"");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert!(v.get("schemaVersion").is_some());
    assert_eq!(std::fs::read(&db).unwrap(), original);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolve_libraries_are_never_written() {
    let dir = scratch("lib");
    let db = library(&dir);
    let other = dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other_db = library(&other);
    let before = std::fs::read(&other_db).unwrap();
    for out in [other_db.clone(), other.join("Project.db-wal"), dir.join("x.json-journal"), other.join("PROJECT.DB")] {
        let r = run(&["import", s(&db), s(&out)], b"");
        assert_eq!(r.status.code(), Some(1), "{}", out.display());
    }
    assert_eq!(std::fs::read(&other_db).unwrap(), before);
    assert_eq!(files(&other), vec!["Project.db"]);
    // An existing SQLite file under another name is not replaced either.
    let renamed = dir.join("backup.json");
    std::fs::copy(&db, &renamed).unwrap();
    let r = run(&["import", s(&db), s(&renamed)], b"");
    assert_eq!(r.status.code(), Some(1));
    assert_eq!(std::fs::read(&renamed).unwrap(), std::fs::read(&db).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

fn opened(prproj: &[u8]) -> serde_json::Value {
    let r = run(&["premiere-open"], prproj);
    assert!(r.status.success());
    serde_json::from_slice(&r.stdout).unwrap()
}

#[test]
fn a_refused_or_failed_premiere_save_leaves_the_destination_as_it_was() {
    let dir = scratch("save");
    let fixture = std::fs::read(repo().join("tests/fixtures/10_audio_volume.prproj")).unwrap();
    let dest = dir.join("Edit.prproj");
    std::fs::write(&dest, &fixture).unwrap();
    // Refused: a new project (not ported), a malformed clip list, an XML-invalid name.
    let new = br#"{"name": "New", "fps": 12, "media": [], "clips": []}"#.to_vec();
    let mut bad_name = opened(&fixture);
    bad_name["name"] = serde_json::json!("Edited\u{1}cut");
    let mut null_clips = opened(&fixture);
    null_clips["clips"] = serde_json::Value::Null;
    for body in [new, serde_json::to_vec(&bad_name).unwrap(), serde_json::to_vec(&null_clips).unwrap()] {
        let r = run(&["premiere-save", "--output", s(&dest)], &body);
        assert_eq!(r.status.code(), Some(1), "{}", String::from_utf8_lossy(&r.stderr));
        assert!(r.stdout.is_empty());
        assert_eq!(std::fs::read(&dest).unwrap(), fixture);
    }
    assert_eq!(files(&dir), vec!["Edit.prproj"]);
    // Success replaces it with a project that reads back.
    let mut edit = opened(&fixture);
    edit["name"] = serde_json::json!("Edited cut");
    let r = run(&["premiere-save", "--output", s(&dest)], &serde_json::to_vec(&edit).unwrap());
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(opened(&std::fs::read(&dest).unwrap())["name"], "Edited cut");
    assert_eq!(files(&dir), vec!["Edit.prproj"]);
    assert!(r.stderr.is_empty(), "{}", String::from_utf8_lossy(&r.stderr));
    // An input colour Premiere does not get is named.
    let mut log = edit.clone();
    log["media"][0]["inputColor"] = serde_json::json!({"space": "sony-slog3"});
    let r = run(&["premiere-save", "--output", s(&dest)], &serde_json::to_vec(&log).unwrap());
    let said = String::from_utf8_lossy(&r.stderr);
    assert!(r.status.success() && said.contains("its input colour (Sony S-Log3 / S-Gamut3) is not carried"), "{said}");
    // A destination that cannot be written: the save fails and changes nothing.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let saved = std::fs::read(&dest).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let probe = std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join("probe"));
        if probe.is_err() {
            // (Skipped when running as root, which may write anywhere.)
            let r = run(&["premiere-save", "--output", s(&dest)], &serde_json::to_vec(&edit).unwrap());
            assert_eq!(r.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&r.stderr).contains("nothing was changed"));
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_file(dir.join("probe"));
        assert_eq!(std::fs::read(&dest).unwrap(), saved);
        assert_eq!(files(&dir), vec!["Edit.prproj"]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_replaced_output_keeps_its_mode_and_owner() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = scratch("mode");
    let fixture = std::fs::read(repo().join("tests/fixtures/10_audio_volume.prproj")).unwrap();
    let dest = dir.join("Edit.prproj");
    std::fs::write(&dest, &fixture).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o640)).unwrap();
    let before = std::fs::metadata(&dest).unwrap();
    let mut edit = opened(&fixture);
    edit["name"] = serde_json::json!("Kept mode");
    let r = run(&["premiere-save", "--output", s(&dest)], &serde_json::to_vec(&edit).unwrap());
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let after = std::fs::metadata(&dest).unwrap();
    assert_ne!(before.ino(), after.ino(), "replaced by a rename");
    assert_eq!(after.permissions().mode() & 0o7777, 0o640);
    assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_replaced_output_keeps_its_set_group_id_bit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("setgid");
    let fixture = std::fs::read(repo().join("tests/fixtures/10_audio_volume.prproj")).unwrap();
    let dest = dir.join("Edit.prproj");
    std::fs::write(&dest, &fixture).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o2640)).unwrap();
    let before = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o7777;
    let mut edit = opened(&fixture);
    edit["name"] = serde_json::json!("Kept bits");
    let r = run(&["premiere-save", "--output", s(&dest)], &serde_json::to_vec(&edit).unwrap());
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    // The mode the file had (0o2640 where this user may set the bit, as on its own files).
    assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o7777, before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_temporary_copy_is_private_until_its_final_mode_is_set() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("private");
    // The usual umask (022) would leave a plain new file readable by everyone.
    let old = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
    let made = splice_nleprojects::cli::create_temp(&dir, "Edit.prproj");
    rustix::process::umask(old);
    let (f, temp) = made.unwrap();
    drop(f);
    // Whatever the umask: a write killed before its final mode leaves nothing others can read.
    assert_eq!(std::fs::metadata(&temp).unwrap().permissions().mode() & 0o7777, 0o600);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn what_a_killed_write_left_is_removed_by_the_next_one() {
    let dir = scratch("killed");
    let fixture = std::fs::read(repo().join("tests/fixtures/10_audio_volume.prproj")).unwrap();
    let dest = dir.join("Edit.prproj");
    std::fs::write(&dest, &fixture).unwrap();
    let mut child = Command::new("true").spawn().unwrap();
    let gone = child.id();
    child.wait().unwrap();
    let left = dir.join(format!(".Edit.prproj.splice-{gone}-1a2b.tmp"));
    let live = dir.join(format!(".Edit.prproj.splice-{}-1a2b.tmp", std::process::id()));
    let other = dir.join(format!(".Other.prproj.splice-{gone}-1a2b.tmp"));
    for p in [&left, &live, &other] {
        std::fs::write(p, b"partial").unwrap();
    }
    let mut edit = opened(&fixture);
    edit["name"] = serde_json::json!("After a kill");
    let r = run(&["premiere-save", "--output", s(&dest)], &serde_json::to_vec(&edit).unwrap());
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(!left.exists(), "a dead process's temporary copy is removed");
    assert!(live.exists() && other.exists(), "a live writer's and another file's are kept");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The last look before a file is replaced: a refusal there leaves it as it was, and the new
/// file is not left beside it.
#[test]
fn a_refusal_right_before_the_replace_leaves_the_file_and_no_temporary() {
    use splice_nleprojects::Error;
    use splice_nleprojects::cli::{Output, write_output_checked};
    let dir = splice_testmedia::scratch("cli-before-replace");
    let dest = dir.join("a.prproj");
    std::fs::write(&dest, [0x1f, 0x8b, 1, 2, 3]).unwrap();
    let check = |_: &[u8]| Ok(());
    let e = write_output_checked(&dest, b"<?xml?>", &[], Output::Premiere, &check, &|| {
        Err(Error::invalid("changed just now"))
    })
    .unwrap_err();
    assert_eq!(e.message, "changed just now");
    assert_eq!(std::fs::read(&dest).unwrap(), [0x1f, 0x8b, 1, 2, 3]);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file");
    write_output_checked(&dest, b"<?xml?>", &[], Output::Premiere, &check, &|| Ok(())).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"<?xml?>");
}

/// What `import` is pointed at: it is never an existing file, unless `--replace` is given and
/// that file is a Splice project.
#[test]
fn import_never_replaces_an_existing_file_unless_told_and_it_is_a_splice_project() {
    let dir = scratch("no-clobber");
    let db = library(&dir);
    let movie = {
        // A movie's first bytes: a `ftyp` box.
        let mut b = vec![0, 0, 0, 0x18];
        b.extend_from_slice(b"ftypmp42");
        b.extend_from_slice(&[0; 200]);
        b
    };
    let others: [(&str, Vec<u8>); 5] = [
        ("shot.mp4", movie),
        ("notes.txt", b"my notes".to_vec()),
        ("xml.prproj", b"<?xml version=\"1.0\"?><PremiereData/>".to_vec()),
        ("object.json", br#"{"hello": 1}"#.to_vec()),
        ("list.json", b"[1, 2, 3]".to_vec()),
    ];
    for replace in [false, true] {
        for (name, bytes) in &others {
            let out = dir.join(name);
            std::fs::write(&out, bytes).unwrap();
            let mut args = vec!["import", s(&db), s(&out)];
            args.extend(replace.then_some("--replace"));
            let r = run(&args, b"");
            assert_eq!(r.status.code(), Some(1), "{name} {replace}: {}", String::from_utf8_lossy(&r.stderr));
            let e = String::from_utf8_lossy(&r.stderr).into_owned();
            assert!(if replace { e.contains("not a Splice project") } else { e.contains("already exists") }, "{e}");
            assert_eq!(&std::fs::read(&out).unwrap(), bytes, "{name} {replace}: left as it was");
        }
    }
    // A new name is written; the project written can be replaced, and only with --replace.
    let out = dir.join("new.splice.json");
    let r = run(&["import", s(&db), s(&out)], b"");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let first = std::fs::read(&out).unwrap();
    let r = run(&["import", s(&db), s(&out)], b"");
    assert_eq!(r.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&r.stderr).contains("--replace"), "{}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(std::fs::read(&out).unwrap(), first);
    // (Still a Splice project, but not the one the import makes.)
    let mut edited: serde_json::Value = serde_json::from_slice(&first).unwrap();
    edited["name"] = "changed".into();
    std::fs::write(&out, serde_json::to_vec(&edited).unwrap()).unwrap();
    let changed = std::fs::read(&out).unwrap();
    let r = run(&["import", s(&db), s(&out), "--replace"], b"");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert_ne!(changed, first, "the file was changed first");
    assert_eq!(std::fs::read(&out).unwrap(), first, "replaced by the import");
    let leftovers: Vec<String> = files(&dir).into_iter().filter(|n| n.contains(".tmp")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// A file that appears at the name while the new one is being written is not replaced.
#[test]
fn a_file_that_appears_while_the_output_is_written_is_not_replaced() {
    use splice_nleprojects::cli::{Output, write_output_checked};
    let dir = scratch("late-file");
    let dest = dir.join("out.splice.json");
    let check = |_: &[u8]| Ok(());
    let e = write_output_checked(&dest, b"{}", &[], Output::SpliceJson, &check, &|| {
        std::fs::write(&dest, b"somebody's footage").unwrap();
        Ok(())
    })
    .unwrap_err();
    assert!(e.message.contains("appeared while it was being written"), "{}", e.message);
    assert_eq!(std::fs::read(&dest).unwrap(), b"somebody's footage");
    assert_eq!(files(&dir), ["out.splice.json"], "no temporary file");
}

/// Runs the binary, killing it after `seconds`: `None` when it had to be killed (it hung).
#[cfg(unix)]
fn run_for(args: &[&str], seconds: u64) -> Option<Output> {
    let mut child = Command::new(exe())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    loop {
        if child.try_wait().unwrap().is_some() {
            return Some(child.wait_with_output().unwrap());
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn fifo(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().expect("mkfifo");
    assert!(made.success());
}

/// A pipe, as input or as output, is refused with a reason instead of waiting for the other end;
/// a link to a regular file still works.
#[cfg(unix)]
#[test]
fn a_pipe_or_other_special_file_is_refused_not_waited_for() {
    let dir = scratch("fifo");
    let db = library(&dir);
    let pipe = dir.join("pipe.prproj");
    fifo(&pipe);
    for args in [vec!["inspect", s(&pipe)], vec!["library-open", s(&pipe)], vec!["import", s(&pipe), "x.json"]] {
        let r = run_for(&args, 10).unwrap_or_else(|| panic!("{args:?} hung on a pipe"));
        let e = String::from_utf8_lossy(&r.stderr).into_owned();
        assert_eq!(r.status.code(), Some(1), "{args:?}: {e}");
        assert!(e.contains("not a regular file"), "{args:?}: {e}");
    }
    for kind in [false, true] {
        let out = dir.join("out.splice.json");
        let _ = std::fs::remove_file(&out);
        fifo(&out);
        let mut args = vec!["import", s(&db), s(&out)];
        args.extend(kind.then_some("--replace"));
        let r = run_for(&args, 10).unwrap_or_else(|| panic!("{args:?} hung on an output pipe"));
        let e = String::from_utf8_lossy(&r.stderr).into_owned();
        assert_eq!(r.status.code(), Some(1), "{e}");
        assert!(e.contains("not a regular file"), "{e}");
        use std::os::unix::fs::FileTypeExt;
        assert!(std::fs::symlink_metadata(&out).unwrap().file_type().is_fifo(), "left as it was");
    }
    // A link to a regular file is followed, as before.
    let link = dir.join("link.db");
    std::os::unix::fs::symlink(&db, &link).unwrap();
    let r = run_for(&["inspect", s(&link)], 20).expect("no hang");
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    // And a device is no project either.
    let r = run_for(&["inspect", "/dev/null"], 10).expect("no hang");
    assert_eq!(r.status.code(), Some(1));
}

/// A project that was not there when it was looked at is new: one that appears in the last moment
/// is never replaced.
#[test]
fn a_premiere_project_that_appears_while_it_is_written_is_not_replaced() {
    use splice_nleprojects::cli::{Output, write_output_checked};
    let dir = splice_testmedia::scratch("cli-appears");
    let dest = dir.join("cut.prproj");
    let appears = || {
        std::fs::write(&dest, b"theirs").unwrap();
        Ok(())
    };
    let e = write_output_checked(&dest, b"ours", &[], Output::Premiere, &|_| Ok(()), &appears).expect_err("refused");
    assert!(e.message.contains("appeared while it was being written"), "{}", e.message);
    assert_eq!(std::fs::read(&dest).unwrap(), b"theirs");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing is left beside it");
    let _ = std::fs::remove_dir_all(&dir);
}
