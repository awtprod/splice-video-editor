//! The Resolve save's refusals, each with its fault injected at the production step it guards
//! (`resolve::save::Hooks`). These are the native counterparts of the reference tests that
//! patch its writer's own functions (`tests/test_resolve_write.py`; they skip under the native
//! switch because a patch cannot reach a subprocess):
//!
//! | Reference test (skipped natively) | Here |
//! |---|---|
//! | `SafetyTests.test_a_failure_leaves_nothing_in_the_library` | `a_failure_at_apply_copy_or_read_back_leaves_nothing_in_the_library` |
//! | `SafetyTests.test_a_full_disk_while_copying_the_seed_is_a_clean_refusal` | `a_full_disk_while_copying_the_seed_is_a_clean_refusal` |
//! | `SafetyTests.test_the_project_is_staged_beside_and_moved_in_with_one_rename` | `the_project_is_staged_beside_and_moved_in_with_one_rename` |
//! | `SafetyTests.test_two_saves_of_one_name_one_wins_the_other_fails_cleanly` | `two_saves_of_one_name_one_wins_the_other_fails_cleanly` |
//! | `TransitionChangeTests.test_the_self_check_compares_transitions_per_cut` | `the_self_check_compares_transitions_per_cut` |
//! | `TransitionChangeTests.test_a_replacement_refused_for_overlap_leaves_the_resolve_crossfade` | `a_replacement_refused_for_overlap_leaves_the_resolve_crossfade` |
//! | `MediaStartSaveTests.test_inserts_from_media_with_two_starts_are_refused_and_reported_per_clip` | `inserts_from_media_with_two_starts_are_refused_and_reported_per_clip` |
//! | `SelfCheckMutantTests.test_an_unmeant_row_change_fails_the_self_check` | `an_unmeant_row_change_fails_the_self_check` |
//! | `SelfCheckMutantTests.test_an_item_read_back_elsewhere_than_meant_fails_the_self_check` | `an_item_read_back_elsewhere_than_meant_fails_the_self_check` |
//! | `SelfCheckMutantTests.test_a_disabled_flag_read_back_otherwise_fails_the_self_check` | `a_disabled_flag_read_back_otherwise_fails_the_self_check` |
//! | `SelfCheckMutantTests.test_a_lost_journal_mode_fails_the_self_check` | `a_lost_journal_mode_fails_the_self_check` |
//! | `SelfCheckMutantTests.test_a_changed_page_size_fails_the_self_check` | `a_changed_page_size_fails_the_self_check` |
//! | `SelfCheckMutantTests.test_a_sidecar_left_beside_the_project_fails_even_a_check` | `a_sidecar_left_beside_the_project_fails_even_a_check` |
//!
//! The seed library is the reference's synthetic fixture (`tests/resolve_fixtures.py show`,
//! media made with FFmpeg). Without Python 3 and FFmpeg the tests are skipped, unless
//! `SPLICE_REQUIRE_FIXTURES` is set (CI's Linux job), when that is a failure.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Condvar, Mutex};

use rusqlite::Connection;
use serde_json::{Value as Json, json};
use splice_nleprojects::resolve::items;
use splice_nleprojects::resolve::rows::Row;
use splice_nleprojects::resolve::save::{self, Context, Hooks, Step};
use splice_nleprojects::resolve::writer::{self, SaveError, TransitionOut};

const NOW: i64 = 1_780_000_000;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Fx {
    dir: PathBuf,
    library: PathBuf,
    db: PathBuf,
    kept: PathBuf,
    drp: PathBuf,
    pic: PathBuf,
    snd: PathBuf,
    ids: Json,
}

impl Drop for Fx {
    fn drop(&mut self) {
        // Folders a test made read-only must be writable again to be removed.
        #[cfg(unix)]
        for p in walk(&self.dir) {
            use std::os::unix::fs::PermissionsExt;
            if p.is_dir() {
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                out.extend(walk(&p));
            }
            out.push(p);
        }
    }
    out
}

fn fixture(tag: &str, grade: bool) -> Option<Fx> {
    let dir = std::env::temp_dir().join(format!("splice-save-{tag}-{}", splice_nleprojects::resolve::uuid4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cmd = Command::new(if cfg!(windows) { "python" } else { "python3" });
    cmd.arg(repo().join("tests/resolve_fixtures.py")).arg("show").arg(dir.join("library")).arg(dir.join("media"));
    if grade {
        cmd.arg("--grade");
    }
    let out = cmd.output();
    let ok = out.as_ref().is_ok_and(|o| o.status.success());
    if !ok {
        let why = match &out {
            Ok(o) => String::from_utf8_lossy(&o.stderr).into_owned(),
            Err(e) => e.to_string(),
        };
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::env::var_os("SPLICE_REQUIRE_FIXTURES").is_none(), "the seed fixture could not be made: {why}");
        eprintln!("skipped: the seed fixture needs Python 3 and FFmpeg ({})", why.lines().last().unwrap_or(""));
        return None;
    }
    let made: Json = serde_json::from_slice(&out.unwrap().stdout).unwrap();
    let p = |k: &str| PathBuf::from(made[k].as_str().unwrap());
    let kept = dir.join("kept.db");
    std::fs::copy(p("db"), &kept).unwrap();
    Some(Fx {
        library: dir.join("library"),
        db: p("db"),
        kept,
        drp: p("drp"),
        pic: p("pic"),
        snd: p("snd"),
        ids: made["ids"].clone(),
        dir,
    })
}

impl Fx {
    fn opened(&self, db: &Path) -> Json {
        let mut project = splice_nleprojects::resolve::open_library_project(
            db,
            splice_nleprojects::resolve::Pick::Index(0),
            None,
            Some(&self.dir),
        )
        .unwrap();
        for m in project["media"].as_array_mut().unwrap() {
            let local = match m["path"].as_str() {
                Some("E:\\Show\\pic.mov") => &self.pic,
                Some("E:\\Show\\snd.wav") => &self.snd,
                _ => continue,
            };
            m["src"] = json!(format!("file:{}", local.display()));
            m["offline"] = json!(false);
        }
        project
    }

    fn project(&self) -> Json {
        self.opened(&self.db)
    }

    fn payload(&self, project: &Json, name: &str, confirm: bool) -> Json {
        json!({
            "library": self.library.to_string_lossy(), "name": name, "timelines": [project],
            "seed": {"kind": "library", "sha256": project["resolveSource"]["sha256"], "path": project["resolveSource"]["path"]},
            "pathMap": [{"from": self.dir.to_string_lossy(), "to": "E:\\Show"}], "confirm": confirm,
        })
    }

    fn context<'h>(&self, payload: &Json, hooks: Hooks<'h>) -> Context<'h> {
        let mut media_files = HashMap::new();
        for t in payload["timelines"].as_array().unwrap() {
            for m in t["media"].as_array().unwrap() {
                if let Some(src) = m["src"].as_str().and_then(|s| s.strip_prefix("file:")) {
                    media_files.insert(format!("file:{src}"), PathBuf::from(src));
                }
            }
        }
        Context {
            original_library: Some(self.kept.clone()),
            original_drp: None,
            scratch: self.dir.clone(),
            media_files,
            drp_seed: false,
            now: NOW,
            hooks,
        }
    }

    fn save(&self, payload: &Json, hooks: Hooks) -> Result<Json, SaveError> {
        save::run(payload, &self.context(payload, hooks))
    }

    fn projects(&self) -> PathBuf {
        self.library.join("Resolve Projects/Users/guest/Projects")
    }

    fn names(&self) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(self.projects())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        n.sort();
        n
    }

    fn tree(&self) -> BTreeMap<String, (bool, Vec<u8>)> {
        walk(&self.library)
            .into_iter()
            .map(|p| {
                let rel = p.strip_prefix(&self.library).unwrap().to_string_lossy().into_owned();
                let content = if p.is_file() { std::fs::read(&p).unwrap() } else { Vec::new() };
                (rel, (p.is_dir(), content))
            })
            .collect()
    }

    fn pictures(&self) -> Vec<String> {
        self.ids["pictures"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
    }
}

fn clips<'a>(project: &'a mut Json, kind: &str) -> Vec<&'a mut Json> {
    project["clips"].as_array_mut().unwrap().iter_mut().filter(|c| c["type"] == kind).collect()
}

fn line<'a>(report: &'a Json, start: &str) -> Option<&'a Json> {
    report["lines"].as_array().unwrap().iter().find(|l| l["what"].as_str().unwrap().starts_with(start))
}

fn transitions(db: &Path) -> Vec<(String, String, String)> {
    let conn = Connection::open(db).unwrap();
    let mut st = conn
        .prepare("SELECT Start, Duration, PrettyType FROM Sm2TiItem WHERE DbType = 'Sm2TiTransition' ORDER BY Start")
        .unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

fn path_of(report: &Json) -> PathBuf {
    PathBuf::from(report["project"]["path"].as_str().unwrap())
}

/// The platform's "disk full" (ENOSPC on Unix, ERROR_DISK_FULL on Windows, where 28 is "out of
/// paper").
fn disk_full() -> std::io::Error {
    std::io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 })
}

// --------------------------------------------------------------------------- SafetyTests

#[test]
fn a_failure_at_apply_copy_or_read_back_leaves_nothing_in_the_library() {
    let Some(fx) = fixture("failure", false) else { return };
    let before = fx.tree();
    let project = fx.project();
    let payload = fx.payload(&project, "Splice cut", true);
    let apply = |step: Step, _: &Path, _: Option<&Connection>| {
        if step == Step::Apply { Err(SaveError::write("injected")) } else { Ok(()) }
    };
    let e = fx.save(&payload, Hooks { at: Some(&apply), ..Default::default() }).unwrap_err();
    assert_eq!((e.class, e.message.as_str()), ("WriteError", "injected"));
    assert_eq!(fx.tree(), before);
    let copy = |step: Step, _: &Path, _: Option<&Connection>| {
        if step == Step::CopySeed { Err(SaveError::os(&disk_full())) } else { Ok(()) }
    };
    assert!(fx.save(&payload, Hooks { at: Some(&copy), ..Default::default() }).is_err());
    assert_eq!(fx.tree(), before);
    let planted = |d: &mut Vec<String>| d.push("a planted difference".into());
    let e = fx.save(&payload, Hooks { read_back: Some(&planted), ..Default::default() }).unwrap_err();
    assert_eq!(e.class, "WriteError");
    assert!(e.message.contains("a planted difference"), "{}", e.message);
    assert_eq!(fx.tree(), before);
    // The control: the same request without a fault is placed.
    assert_eq!(fx.save(&payload, Hooks::default()).unwrap()["written"], json!(true));
}

/// The kept copy is taken for the project that was opened by what it holds, not by its name.
#[test]
fn a_kept_copy_that_is_not_the_version_opened_is_refused() {
    let Some(fx) = fixture("other-revision", false) else { return };
    let payload = fx.payload(&fx.project(), "Splice cut", true);
    // Another revision of the same project, its timeline as it was: a track has another name.
    let conn = Connection::open(&fx.kept).unwrap();
    let named = conn.execute("UPDATE Sm2TiTrack SET UserDefinedName = 'Another revision'", []).unwrap();
    assert!(named > 0);
    conn.close().unwrap();
    let before = fx.tree();
    let e = fx.save(&payload, Hooks::default()).unwrap_err();
    assert!(e.message.contains("not the version that was opened"), "{}", e.message);
    assert_eq!(fx.tree(), before);
}

#[test]
fn a_full_disk_while_copying_the_seed_is_a_clean_refusal() {
    let Some(fx) = fixture("full", false) else { return };
    let before = fx.tree();
    let project = fx.project();
    let full = |step: Step, target: &Path, _: Option<&Connection>| {
        if step == Step::CopySeed {
            std::fs::write(target, b"partial").unwrap();
            return Err(SaveError::os(&disk_full()));
        }
        Ok(())
    };
    let e =
        fx.save(&fx.payload(&project, "Full disk", true), Hooks { at: Some(&full), ..Default::default() }).unwrap_err();
    assert_eq!(e.class, "ResolveError");
    assert!(
        e.message.contains("could not copy the seed project into the library (")
            && e.message.contains("nothing was placed"),
        "{}",
        e.message
    );
    assert_eq!(fx.tree(), before);
}

#[test]
fn the_project_is_staged_beside_and_moved_in_with_one_rename() {
    let Some(fx) = fixture("staged", false) else { return };
    let moves = Mutex::new(Vec::new());
    let spy = |step: Step, folder: &Path, _: Option<&Connection>| {
        if step == Step::Rename {
            assert!(folder.is_dir());
            assert_eq!(folder.parent().unwrap().parent().unwrap().file_name().unwrap(), ".splice-staging");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                assert_eq!(std::fs::metadata(folder).unwrap().dev(), std::fs::metadata(fx.projects()).unwrap().dev());
            }
            moves.lock().unwrap().push(folder.to_path_buf());
        }
        Ok(())
    };
    let report = fx
        .save(&fx.payload(&fx.project(), "Splice cut", true), Hooks { at: Some(&spy), ..Default::default() })
        .unwrap();
    assert_eq!(moves.lock().unwrap().len(), 1);
    assert!(!fx.library.join("Resolve Projects/.splice-staging").exists());
    assert!(path_of(&report).is_file());
}

#[test]
fn the_look_of_the_captions_is_reported_as_not_written() {
    let Some(fx) = fixture("caption-look", false) else { return };
    let mut project = fx.project();
    let saved = |p: &Json, name: &str| fx.save(&fx.payload(p, name, true), Hooks::default()).unwrap();
    assert!(line(&saved(&project, "Without"), "The look of the captions").is_none());
    project["captionStyle"] = json!({"fontSize": 6});
    assert!(line(&saved(&project, "With"), "The look of the captions").is_some());
}

#[test]
fn two_saves_of_one_name_one_wins_the_other_fails_cleanly() {
    let Some(fx) = fixture("race", false) else { return };
    let project = fx.project();
    let gate = (Mutex::new((false, false)), Condvar::new()); // (entered, released)
    let slow = |step: Step, _: &Path, _: Option<&Connection>| {
        if step == Step::Apply {
            let (lock, cv) = &gate;
            let mut g = lock.lock().unwrap();
            g.0 = true;
            cv.notify_all();
            while !g.1 {
                g = cv.wait(g).unwrap();
            }
        }
        Ok(())
    };
    let first = std::thread::scope(|scope| {
        let handle = scope
            .spawn(|| fx.save(&fx.payload(&project, "Race", true), Hooks { at: Some(&slow), ..Default::default() }));
        {
            let (lock, cv) = &gate;
            let mut g = lock.lock().unwrap();
            while !g.0 {
                g = cv.wait(g).unwrap();
            }
        }
        let second = fx.save(&fx.payload(&project, "RACE", true), Hooks::default()).unwrap_err();
        assert_eq!(second.class, "PlaceError");
        assert!(second.message.contains("Another save"), "{}", second.message);
        {
            let (lock, cv) = &gate;
            lock.lock().unwrap().1 = true;
            cv.notify_all();
        }
        handle.join().unwrap()
    });
    assert_eq!(first.unwrap()["written"], json!(true));
    assert_eq!(fx.names(), ["Race", "Seed project", "Template"]);
    assert!(!fx.library.join("Resolve Projects/.splice-staging").exists());
}

// --------------------------------------------------------------------------- TransitionChangeTests

#[test]
fn the_self_check_compares_transitions_per_cut() {
    let Some(fx) = fixture("doubled", false) else { return };
    let before = fx.tree();
    let project = fx.project();
    // The writer's old fault: a second crossfade written on a cut that keeps one.
    let doubled = |out: &mut Vec<TransitionOut>, inserts: &mut Vec<(String, Row)>, rate, id: String| {
        let first = out.iter().find(|t| t.kind == "audio").cloned().unwrap();
        let (row, _join) = items::author_transition(
            "Cross Fade +3 dB",
            &first.track,
            0,
            first.start + items::frames_before(4),
            4,
            rate,
            &id,
        )
        .unwrap();
        inserts.push(("Sm2TiItem".into(), row));
        out.push(TransitionOut {
            id,
            track: first.track.clone(),
            start: first.start,
            duration: 4,
            seed: false,
            pretty: Some("Cross Fade +3DB".into()),
            kind: "audio",
        });
    };
    let e = fx
        .save(&fx.payload(&project, "Doubled", true), Hooks { transitions: Some(&doubled), ..Default::default() })
        .unwrap_err();
    assert_eq!(e.class, "WriteError");
    assert!(e.message.contains("overlap"), "{}", e.message);
    assert_eq!(fx.tree(), before);
}

#[test]
fn a_replacement_refused_for_overlap_leaves_the_resolve_crossfade() {
    let Some(fx) = fixture("kept", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let seed = transitions(&fx.db);
    for c in project["clips"].as_array_mut().unwrap() {
        if c.get("resolveTransitionId").is_some_and(|v| !v.is_null()) {
            c["transitionDuration"] = json!(12.0 / fps);
            c["transitionBefore"] = json!(6.0 / fps);
            break;
        }
    }
    // As if another transition overlapped the changed one (no fixture has two seed ones).
    let refuse = |call: usize, spans: &[(String, (f64, f64))], kept: &HashMap<String, Vec<(f64, f64, String)>>| {
        if call == 0 && !spans.is_empty() { Some(0) } else { writer::first_overlap(spans, kept) }
    };
    let report = fx
        .save(&fx.payload(&project, "Kept", true), Hooks { first_overlap: Some(&refuse), ..Default::default() })
        .unwrap();
    assert_eq!(transitions(&path_of(&report)), seed);
    let l = line(&report, "Changes to Resolve transitions").unwrap();
    assert!(l["what"].as_str().unwrap().contains("it would overlap another transition"));
    assert!(line(&report, "Resolve sound crossfades changed").is_none());
    // The control: without the refusal the changed crossfade is written anew.
    let report = fx.save(&fx.payload(&project, "Written", true), Hooks::default()).unwrap();
    assert_ne!(transitions(&path_of(&report)), seed);
    assert!(line(&report, "Resolve sound crossfades changed").is_some());
}

// --------------------------------------------------------------------------- MediaStartSaveTests

#[test]
fn inserts_from_media_with_two_starts_are_refused_and_reported_per_clip() {
    let Some(fx) = fixture("starts", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let pic = project["media"].as_array().unwrap().iter().find(|m| m["path"] == "E:\\Show\\pic.mov").cloned().unwrap();
    let end = project["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["start"].as_f64().unwrap() + c["duration"].as_f64().unwrap())
        .fold(0.0, f64::max);
    project["clips"].as_array_mut().unwrap().push(json!({"id": "ins", "type": "video", "track": 1, "start": end,
        "duration": 4.0 / fps, "in": 0, "mediaId": pic["id"]}));
    let two_starts = |v: &mut items::MediaView| {
        if v.picture {
            v.sound_start = Some(v.start_seconds + 2668.4);
        }
    };
    let conn = Connection::open(&fx.kept).unwrap();
    conn.execute(
        "UPDATE Sm2TiItem SET MediaStartTime = MediaStartTime + 1.0 WHERE Sm2TiItem_id = ?",
        [&fx.pictures()[0]],
    )
    .unwrap();
    drop(conn);
    let hooks = Hooks { media_view: Some(&two_starts), ..Default::default() };
    // (The project opened is the one changed here.)
    let mut payload = fx.payload(&project, "Splice cut", false);
    payload["seed"]["sha256"] = json!(splice_nleprojects::resolve::source::file_sha256(&fx.kept).unwrap());
    let report = fx.save(&payload, hooks).unwrap();
    let l = line(&report, "New clips from media whose picture").unwrap();
    assert_eq!((l["status"].as_str().unwrap(), l["count"].as_i64().unwrap()), ("not written", 1));
    assert!(l["all"][0].as_str().unwrap().contains("different starts"));
    // When the clip's items on the timeline agree, the new item takes their value.
    std::fs::copy(&fx.db, &fx.kept).unwrap();
    let report = fx.save(&fx.payload(&project, "Splice cut", true), hooks).unwrap();
    let conn = Connection::open(path_of(&report)).unwrap();
    let held: std::collections::BTreeSet<String> = conn
        .prepare("SELECT MediaStartTime FROM Sm2TiItem WHERE DbType = 'Sm2TiVideoClip' AND MediaRef = ?")
        .unwrap()
        .query_map([pic["resolveMediaId"].as_str().unwrap()], |r| r.get::<_, f64>(0))
        .unwrap()
        .map(|v| v.unwrap().to_bits().to_string())
        .collect();
    assert_eq!(held.len(), 1);
    // When they hold the sound start, nothing proves what a separately placed item gets.
    let held_sound = |v: &mut items::MediaView| {
        if v.picture {
            v.sound_start = Some(v.start_seconds);
            v.start_seconds += 2668.4;
        }
    };
    let report = fx
        .save(
            &fx.payload(&project, "Splice cut 2", false),
            Hooks { media_view: Some(&held_sound), ..Default::default() },
        )
        .unwrap();
    let l = line(&report, "New clips from media whose picture").unwrap();
    assert_eq!(l["count"].as_i64().unwrap(), 1);
    assert!(l["all"][0].as_str().unwrap().contains("hold the sound start"));
}

// --------------------------------------------------------------------------- SelfCheckMutantTests

type Fault = Box<dyn Fn(&Connection, &Path) + Sync>;

/// A fault planted right after the writer's own changes must stop the save, and nothing is
/// placed; the same request without the fault is placed (the control). None without a fixture.
fn planted(tag: &str, fault: impl Fn(&Fx) -> Fault, confirm: bool, trim: bool) -> Option<String> {
    let fx = fixture(tag, false)?;
    let fault = fault(&fx);
    let mut project = fx.project();
    if trim {
        let fps = project["fps"].as_f64().unwrap();
        let mut v = clips(&mut project, "video");
        let d = v[0]["duration"].as_f64().unwrap();
        v[0]["duration"] = json!(d - 2.0 / fps);
    }
    let before = fx.tree();
    let at = |step: Step, target: &Path, conn: Option<&Connection>| {
        if step == Step::AfterApply {
            fault(conn.unwrap(), target);
        }
        Ok(())
    };
    let e =
        fx.save(&fx.payload(&project, "Planted", confirm), Hooks { at: Some(&at), ..Default::default() }).unwrap_err();
    assert!(e.class == "WriteError" || e.class == "PlaceError", "{e:?}");
    assert_eq!(fx.tree(), before);
    assert_eq!(fx.save(&fx.payload(&project, "Control", confirm), Hooks::default()).unwrap()["ok"], json!(true));
    Some(e.message)
}

#[test]
fn an_unmeant_row_change_fails_the_self_check() {
    let fault = |_: &Fx| -> Fault {
        Box::new(|c: &Connection, _: &Path| {
            c.execute("UPDATE Sm2MpFolder SET Name = 'Changed'", []).unwrap();
        })
    };
    let Some(m) = planted("unmeant", fault, true, false) else { return };
    assert!(m.contains("did not mean to change"), "{m}");
}

#[test]
fn an_item_read_back_elsewhere_than_meant_fails_the_self_check() {
    let fault = |fx: &Fx| -> Fault {
        let item = fx.pictures()[0].clone();
        Box::new(move |c: &Connection, _: &Path| {
            c.execute("UPDATE Sm2TiItem SET Duration = CAST(Duration AS INTEGER) - 1 WHERE Sm2TiItem_id = ?", [&item])
                .unwrap();
        })
    };
    let Some(m) = planted("moved", fault, true, true) else { return };
    assert!(m.contains("read back as"), "{m}");
}

#[test]
fn a_disabled_flag_read_back_otherwise_fails_the_self_check() {
    let fault = |fx: &Fx| -> Fault {
        let item = fx.pictures()[0].clone();
        Box::new(move |c: &Connection, _: &Path| {
            c.execute("UPDATE Sm2TiItem SET Flags = Flags | 2 WHERE Sm2TiItem_id = ?", [&item]).unwrap();
        })
    };
    let Some(m) = planted("flag", fault, true, true) else { return };
    assert!(m.contains("disabled is True"), "{m}");
}

#[test]
fn a_lost_journal_mode_fails_the_self_check() {
    let fault = |_: &Fx| -> Fault {
        Box::new(|c: &Connection, _: &Path| {
            let _: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)).unwrap();
        })
    };
    let Some(m) = planted("journal", fault, true, false) else { return };
    assert!(m.contains("journal mode"), "{m}");
}

#[test]
fn a_changed_page_size_fails_the_self_check() {
    let fault = |_: &Fx| -> Fault {
        Box::new(|c: &Connection, _: &Path| {
            let size: i64 = c.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
            c.execute_batch(&format!("PRAGMA page_size = {}; VACUUM;", if size != 8192 { 8192 } else { 4096 }))
                .unwrap();
        })
    };
    let Some(m) = planted("page", fault, true, false) else { return };
    assert!(m.contains("page size"), "{m}");
}

#[test]
fn a_sidecar_left_beside_the_project_fails_even_a_check() {
    let fault = |_: &Fx| -> Fault {
        Box::new(|_: &Connection, target: &Path| {
            let mut side = target.as_os_str().to_owned();
            side.push("-journal");
            std::fs::write(side, b"").unwrap();
        })
    };
    let Some(m) = planted("sidecar", fault, false, false) else { return };
    assert!(m.contains("Project.db-journal"), "{m}");
}

// --------------------------------------------------------------------------- review findings

/// A new clip whose file cannot be measured here (an unknown time zone, say) is never left out
/// of a placed project: the save is refused and nothing is placed; a check still reports it.
#[test]
fn a_save_never_places_a_project_with_a_clip_left_out() {
    let Some(fx) = fixture("unmeasured", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let new = fx.dir.join("new.wav");
    std::fs::copy(&fx.snd, &new).unwrap();
    project["media"].as_array_mut().unwrap().push(json!({"id": "mnew", "name": "new.wav",
        "src": format!("file:{}", new.display()), "type": "audio"}));
    project["clips"].as_array_mut().unwrap().push(json!({"id": "n1", "type": "audio", "track": -2, "start": 0.0,
        "duration": 15.0 / fps, "in": 0, "mediaId": "mnew", "speed": 1}));
    let before = fx.tree();
    let zone = |_: &Path, _: &str| {
        Some(Err(splice_nleprojects::resolve::mediapool::refuse(
            "bad_facts",
            "the time zone of this computer is not known",
            "",
        )))
    };
    let hooks = Hooks { measure: Some(&zone), ..Default::default() };
    let e = fx.save(&fx.payload(&project, "Unmeasured", true), hooks).unwrap_err();
    assert_eq!(e.class, "WriteError");
    assert!(e.message.contains("1 clip(s) would be left out") && e.message.contains("time zone"), "{}", e.message);
    assert_eq!(fx.tree(), before);
    let check = fx.save(&fx.payload(&project, "Unmeasured", false), hooks).unwrap();
    assert_eq!(check["written"], json!(false));
    assert!(line(&check, "New media files that could not be measured").is_some());
    // The control: measured, the clip is placed (seven clips read back).
    let report = fx.save(&fx.payload(&project, "Measured", true), Hooks::default()).unwrap();
    let again = fx.opened(&path_of(&report));
    assert_eq!(again["clips"].as_array().unwrap().len(), project["clips"].as_array().unwrap().len());
}

/// A `.drp` seed needs the caller's converter, exactly as the reference's `drp_seed=None`
/// default: an omitted or false `drpSeed` refuses even with "allow unproven changes".
#[test]
fn a_drp_seed_needs_the_callers_converter_as_the_reference_does() {
    let Some(fx) = fixture("drp", false) else { return };
    let mut project = fx.project();
    use sha2::Digest;
    let sha: String =
        sha2::Sha256::digest(std::fs::read(&fx.drp).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
    project["resolveSource"]["sha256"] = json!(sha);
    let mut payload = fx.payload(&project, "From drp", true);
    payload["seed"] = json!({"kind": "drp", "sha256": sha});
    payload["allow"] = json!({"unproven": true});
    let request = |drp_seed: Option<Json>| {
        let mut r = json!({"payload": payload, "originals": {"library": null, "drp": fx.drp.to_string_lossy()},
            "scratch": fx.dir.to_string_lossy(), "media": {}});
        if let Some(v) = drp_seed {
            r["drpSeed"] = v;
        }
        r
    };
    let before = fx.tree();
    for refused in [None, Some(json!(false)), Some(json!("true")), Some(json!(1))] {
        let e = splice_nleprojects::cli::resolve_save(&request(refused.clone())).unwrap_err();
        assert_eq!(e.class, "ResolveError", "{refused:?}");
        assert!(e.message.contains("needs a Resolve 21 project"), "{}", e.message);
        assert_eq!(fx.tree(), before);
    }
    let report = splice_nleprojects::cli::resolve_save(&request(Some(json!(true)))).unwrap();
    assert_eq!(report["written"], json!(true));
    // A kept .drp that is not the version the project carries is refused before anything is made.
    // (Another real .drp, so only its version is wrong.)
    let other = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/sample.drp");
    let mut wrong = request(Some(json!(true)));
    wrong["originals"]["drp"] = json!(other.to_string_lossy());
    wrong["payload"]["name"] = json!("Wrong version");
    let before = fx.tree();
    let e = splice_nleprojects::cli::resolve_save(&wrong).unwrap_err();
    assert!(e.message.contains("damaged or is not the version"), "{}", e.message);
    assert_eq!(fx.tree(), before);
}

#[test]
fn a_sound_that_follows_an_unwritten_picture_transition_is_named_with_it() {
    let Some(fx) = fixture("follows", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    // A picture and its linked sound, starting together.
    let start = {
        let sounds: Vec<Json> = clips(&mut project, "audio").iter().map(|c| (**c).clone()).collect();
        let mut pictures = clips(&mut project, "video");
        let picture = pictures
            .iter_mut()
            .find(|c| sounds.iter().any(|s| s["linkGroup"].is_string() && s["linkGroup"] == c["linkGroup"]))
            .expect("a linked pair");
        for (k, v) in [("transitionDuration", 12.0 / fps), ("transitionBefore", 0.0)] {
            picture[k] = json!(v);
        }
        picture["start"].as_f64().unwrap()
    };
    let sounds = "Sound crossfades that follow a picture transition";
    let dips = "Sound dips that follow a picture transition";
    let mut run = |name: &str, style: &str, own: &str| {
        for c in clips(&mut project, "video") {
            if c["start"] == json!(start) && c["transitionDuration"] == json!(12.0 / fps) {
                c["transition"] = json!(style);
            }
        }
        for c in clips(&mut project, "audio") {
            if c["start"] == json!(start) {
                c["audioTransition"] = json!(own);
            }
        }
        fx.save(&fx.payload(&project, name, true), Hooks::default()).unwrap()
    };
    for (name, style, there, not) in [("Cross", "dissolve", sounds, dips), ("Dip", "fade", dips, sounds)] {
        let report = run(name, style, "auto");
        assert!(line(&report, "Picture transitions and fades").is_some(), "{report}");
        let l = line(&report, there).unwrap_or_else(|| panic!("{report}"));
        assert!(l["all"].to_string().contains(&format!("at {start:.2} s")), "{l}");
        assert!(line(&report, not).is_none(), "{report}");
    }
    // Told to cut, it is not among them; nor with no transition at all.
    for (name, style, own) in [("Told", "dissolve", "cut"), ("None", "none", "auto")] {
        let report = run(name, style, own);
        assert!(line(&report, sounds).is_none() && line(&report, dips).is_none(), "{report}");
    }
}

/// Resolve's own input colour setting is not written: the save's report names it.
#[test]
fn an_input_colour_is_named_as_not_written() {
    let Some(fx) = fixture("input-colour", false) else { return };
    let mut project = fx.project();
    let start = "Source input colours";
    let report = fx.save(&fx.payload(&project, "Plain", false), Hooks::default()).unwrap();
    assert!(line(&report, start).is_none());
    let m = project["media"].as_array_mut().unwrap().iter_mut().find(|m| m["path"] == "E:\\Show\\pic.mov").unwrap();
    m["inputColor"] = json!({"space": "arri-logc4"});
    let report = fx.save(&fx.payload(&project, "Log", false), Hooks::default()).unwrap();
    let named = line(&report, start).unwrap_or_else(|| panic!("{report}"));
    assert!(named.to_string().contains("ARRI LogC4"), "{named}");
}

/// Nor are secondary colour corrections.
#[test]
fn secondary_corrections_are_named_as_not_written() {
    let Some(fx) = fixture("secondaries", false) else { return };
    let mut project = fx.project();
    let start = "Splice secondary corrections";
    let colours = "Splice color adjustments";
    let clip = project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["type"] == "video").unwrap();
    clip["color"] = json!({"exposure": 1.0});
    let plain = fx.save(&fx.payload(&project, "Plain", false), Hooks::default()).unwrap();
    assert!(line(&plain, start).is_none());
    let clip = project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["type"] == "video").unwrap();
    clip["color"]["secondaries"] = json!([{"id": 1, "name": "Skin", "correction": {"saturation": 50}}]);
    clip["color"]["secondaryKeyframes"] = json!({"secondary.1.hue": [{"time": 0.0, "value": 5.0}]});
    let report = fx.save(&fx.payload(&project, "Skin", false), Hooks::default()).unwrap();
    assert!(line(&report, start).is_some(), "{report}");
    assert_eq!(line(&report, colours), line(&plain, colours), "the primary's words are as they were");
}

/// Nor are tone, vibrance and the curves over hue: they are among the colour adjustments, in words.
#[test]
fn tone_is_named_as_not_written() {
    let Some(fx) = fixture("tone", false) else { return };
    let start = "Splice color adjustments";
    let report = |name: &str, color: Json| {
        let mut project = fx.project();
        let clip = project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["type"] == "video").unwrap();
        clip["color"] = color;
        fx.save(&fx.payload(&project, name, false), Hooks::default()).unwrap()
    };
    let none = report("None", json!({"highlights": 0, "vibrance": 0.0}));
    assert!(line(&none, start).is_none(), "{none}");
    let keys = json!({"shadows": [{"time": 0.0, "value": 5.0}]});
    let some = report("Some", json!({"highlights": -20, "toneKeyframes": keys, "grade": {"hueHue": [[0.1, 20]]}}));
    let said = line(&some, start).expect("named");
    assert!(["highlights", "keyframes of the tone", "grade"].iter().all(|w| said.to_string().contains(w)), "{some}");
}

/// Blur, glow and so on are named; a part Splice hides lies open in Resolve, which is a
/// warning of its own.
#[test]
fn a_hidden_part_that_resolve_shows_is_a_warning() {
    let Some(fx) = fixture("finish", false) else { return };
    let save = |name: &str, extra: Json| {
        let mut project = fx.project();
        let clip = project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["type"] == "video").unwrap();
        clip.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        fx.save(&fx.payload(&project, name, false), Hooks::default()).unwrap()
    };
    let start = "Blur, glow, flip and the like";
    let blurred = save("Blurred", json!({"finish": {"blur": {"amount": 2}}}));
    assert!(line(&blurred, start).is_some() && blurred.get("warning").is_none(), "{blurred}");
    let less = save("Less noise", json!({"denoise": {"luma": 80}}));
    assert!(line(&less, "Noise reduction").is_some() && line(&less, start).is_none(), "{less}");
    assert!(line(&blurred, "Noise reduction").is_none(), "{blurred}");
    let depth = save("Depth", json!({"effects": {"masks": [{"shape": "depth"}]}}));
    assert!(line(&depth, "Depth and subject masks").is_some(), "{depth}");
    assert!(line(&blurred, "Depth and subject masks").is_none(), "{blurred}");
    let face = json!([{"id": 1, "name": "Face", "correction": {"mosaic": 8}}]);
    let hidden = save("Hidden", json!({"color": {"secondaries": face}}));
    let warning = hidden["warning"].as_str().unwrap_or_else(|| panic!("{hidden}"));
    assert!(
        warning.starts_with("WARNING: hidden parts of the picture (a face, a number plate) will be visible"),
        "{warning}"
    );
    assert!(line(&hidden, start).is_none());
    let squares = save("Squares", json!({"finish": {"mosaic": {"amount": 8}}}));
    assert_eq!(squares["warning"].as_str().map(|w| w.starts_with("WARNING: hidden parts")), Some(true), "{squares}");
    assert!(line(&squares, start).is_some());
    let off = save("Off", json!({"color": {"secondaries": face}, "enabled": false}));
    assert!(off.get("warning").is_none(), "{off}");
}

/// A file in a Linux or macOS folder is written to the timeline with slashes all through,
/// never a backslash in the middle (Resolve would read that as part of the file name).
#[cfg(unix)]
#[test]
fn a_new_clip_from_a_posix_folder_is_written_with_a_posix_path() {
    let Some(fx) = fixture("posix-path", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let new = fx.dir.join("new.wav");
    std::fs::copy(&fx.snd, &new).unwrap();
    project["media"].as_array_mut().unwrap().push(json!({"id": "mnew", "name": "new.wav",
        "src": format!("file:{}", new.display()), "type": "audio"}));
    project["clips"].as_array_mut().unwrap().push(json!({"id": "n1", "type": "audio", "track": -2, "start": 0.0,
        "duration": 15.0 / fps, "in": 0, "mediaId": "mnew", "speed": 1}));
    let mut payload = fx.payload(&project, "Posix", true);
    payload["pathMap"] = json!([]);
    payload["allow"] = json!({"unverifiedMedia": true});
    let report = fx.save(&payload, Hooks::default()).unwrap();
    let conn = Connection::open(path_of(&report)).unwrap();
    let paths: Vec<String> = conn
        .prepare("SELECT MediaFilePath FROM Sm2TiItem WHERE MediaFilePath LIKE '%new.wav'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(paths, vec![new.to_string_lossy().into_owned()]);
}

/// A `.drp` whose members are XML of `spaces` blanks each, the first declaring a size of `declared`.
fn big_drp(path: &Path, members: usize, spaces: usize, declared: Option<u32>) {
    let mut body = b"<SM_Project DbId=\"x\">".to_vec();
    body.resize(body.len() + spaces, b' ');
    body.extend(b"</SM_Project>");
    let names: Vec<String> = (0..members).map(|i| format!("m{i}.xml")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &body[..])).collect();
    let mut zip = splice_nleprojects::zip::write(&entries);
    if let Some(size) = declared {
        // The central directory entry of the first member: its uncompressed size is 24 bytes in.
        let at = zip.windows(4).position(|w| w == [0x50, 0x4b, 0x01, 0x02]).unwrap();
        zip[at + 24..at + 28].copy_from_slice(&size.to_le_bytes());
    }
    std::fs::write(path, zip).unwrap();
}

fn seed_from(fx: &Fx, drp: &Path) -> Result<(), SaveError> {
    let mut report = writer::Report::default();
    splice_nleprojects::resolve::drp_seed::make_seed(drp, &fx.db, &fx.dir.join("seeded.db"), &mut report, true)
}

/// The size a member declares can be false; what comes out of it is what is held to the limit.
#[test]
fn a_drp_member_that_expands_past_its_declared_size_is_refused() {
    let Some(fx) = fixture("drp-spoof", false) else { return };
    let drp = fx.dir.join("spoof.drp");
    big_drp(&drp, 1, 129 << 20, Some(100));
    let e = seed_from(&fx, &drp).unwrap_err();
    assert!(e.message.contains("larger than Splice reads"), "{}", e.message);
}

/// Members that are each within the limit but together past the XML total are refused too.
#[test]
fn a_drp_whose_members_together_hold_too_much_xml_is_refused() {
    let Some(fx) = fixture("drp-total", false) else { return };
    let drp = fx.dir.join("total.drp");
    big_drp(&drp, 4, 100 << 20, None);
    let e = seed_from(&fx, &drp).unwrap_err();
    assert!(e.message.contains("larger than Splice reads"), "{}", e.message);
}

/// Each bin's media list as written: `(bin, [(index, clip)])` in index order.
#[cfg(unix)]
fn media_lists(db: &Path) -> BTreeMap<String, Vec<(i64, String)>> {
    let conn = Connection::open(db).unwrap();
    let mut st = conn
        .prepare(
            "SELECT DbOwner, DbIndex, DbAssociate FROM Sm2MpFolder_Sm2MpMedia WHERE DbPropertyName = 'MediaVec' \
             ORDER BY DbOwner, DbIndex",
        )
        .unwrap();
    let mut lists: BTreeMap<String, Vec<(i64, String)>> = BTreeMap::new();
    for row in st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap() {
        let (bin, index, clip): (String, i64, String) = row.unwrap();
        lists.entry(bin).or_default().push((index, clip));
    }
    lists
}

/// A template whose own clips share the timeline's bin: they go (`keepTemplateMedia` off), the new
/// clip comes in, and every bin's list counts 0, 1, 2... with what stayed in its old order.
#[cfg(unix)]
#[test]
fn a_template_save_leaves_every_media_list_without_gaps() {
    let Some(fx) = fixture("template-gap", false) else { return };
    // Move the template's two clips from their own bin into the timeline's.
    let lists = media_lists(&fx.db);
    let (timeline_bin, own) = (lists.keys().next().unwrap().clone(), lists.keys().nth(1).unwrap().clone());
    let conn = Connection::open(&fx.db).unwrap();
    for (index, (_, clip)) in lists[&own].iter().enumerate() {
        conn.execute(
            "UPDATE Sm2MpFolder_Sm2MpMedia SET DbOwner = ?, DbIndex = ? WHERE DbAssociate = ? AND DbPropertyName = 'MediaVec'",
            rusqlite::params![timeline_bin, index as i64 + 1, clip],
        )
        .unwrap();
        conn.execute(
            "UPDATE Sm2MpMedia SET MpFolder = ?1, Sm2MpFolder_id = ?1 WHERE Sm2MpMedia_id = ?2",
            rusqlite::params![timeline_bin, clip],
        )
        .unwrap();
    }
    drop(conn);
    let before = media_lists(&fx.db);
    assert_eq!(before[&timeline_bin].len(), 3, "{before:?}");
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let new = fx.dir.join("brand_new.wav");
    std::fs::copy(&fx.snd, &new).unwrap();
    project["media"] =
        json!([{"id": "mnew", "name": "brand_new.wav", "src": format!("file:{}", new.display()), "type": "audio"}]);
    project["clips"] = json!([{"id": "n1", "type": "audio", "track": -1, "start": 0.0, "duration": 15.0 / fps, "in": 0,
        "mediaId": "mnew", "speed": 1}]);
    let mut payload = fx.payload(&project, "From template", true);
    payload["pathMap"] = json!([]);
    payload["allow"] = json!({"unverifiedMedia": true});
    payload["seed"] = json!({"kind": "template", "path": fx.db.to_string_lossy()});
    let report = fx.save(&payload, Hooks::default()).unwrap();
    let after = media_lists(&path_of(&report));
    for (bin, list) in &after {
        let indexes: Vec<i64> = list.iter().map(|(i, _)| *i).collect();
        assert_eq!(indexes, (0..list.len() as i64).collect::<Vec<_>>(), "bin {bin}: {list:?}");
        // What was there before and is still there keeps its order.
        let was: Vec<&String> = before.get(bin).map(|l| l.iter().map(|(_, c)| c).collect()).unwrap_or_default();
        let kept: Vec<&String> = list.iter().map(|(_, c)| c).filter(|c| was.contains(c)).collect();
        let expect: Vec<&String> = was.iter().copied().filter(|c| kept.contains(c)).collect();
        assert_eq!(kept, expect, "bin {bin}");
    }
    // The timeline itself and the new clip are all that is left in its bin.
    assert_eq!(after[&timeline_bin].len(), 2, "{after:?}");
}

// --------------------------------------------------------------------------- what Splice never showed

impl Fx {
    /// Change the seed project, then keep a copy of it as the version that is opened.
    fn change_seed(&self, f: impl FnOnce(&Connection)) {
        let conn = Connection::open(&self.db).unwrap();
        f(&conn);
        conn.close().unwrap();
        std::fs::copy(&self.db, &self.kept).unwrap();
    }
}

/// A copy of a row of one table under a new id (and the given column values).
fn clone_row(conn: &Connection, table: &str, id_col: &str, id: &str, new: &str, set: &str) {
    conn.execute_batch(&format!(
        "CREATE TEMP TABLE one AS SELECT * FROM {table} WHERE {id_col} = '{id}';
         UPDATE one SET {id_col} = '{new}'{set};
         INSERT INTO {table} SELECT * FROM one; DROP TABLE one;"
    ))
    .unwrap();
}

fn new_id(n: u32) -> String {
    format!("ff{n:06x}-5eed-4000-8000-{n:012x}")
}

fn item_ids(db: &Path) -> Vec<String> {
    let conn = Connection::open(db).unwrap();
    let mut st = conn.prepare("SELECT Sm2TiItem_id FROM Sm2TiItem ORDER BY Sm2TiItem_id").unwrap();
    st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The seed with 65 picture tracks: the third picture, and a transition of its own, are on the last.
fn with_a_65th_track(fx: &Fx) -> (String, String) {
    let v2 = fx.ids["v2"].as_str().unwrap().to_string();
    let container = "00000008-5eed-4000-8000-000000000008";
    let (picture, transition) = (fx.pictures()[2].clone(), new_id(9000));
    let mut last = String::new();
    fx.change_seed(|c| {
        for n in 3..=65u32 {
            last = new_id(n);
            clone_row(c, "Sm2TiTrack", "Sm2TiTrack_id", &v2, &last, "");
            c.execute(
                "INSERT INTO Sm2SequenceContainer_Sm2TiTrack VALUES (?, ?, 'VideoTrackVec', ?)",
                rusqlite::params![container, last, n as i64 - 1],
            )
            .unwrap();
        }
        c.execute("UPDATE Sm2TiItem_Sm2TiTrack SET DbOwner = ? WHERE DbAssociate = ?", [&last, &picture]).unwrap();
        c.execute("UPDATE Sm2TiItem SET Sm2TiTrack_id = ? WHERE Sm2TiItem_id = ?", [&last, &picture]).unwrap();
        // A picture transition on that track too.
        let seed = fx.ids["transition"].as_str().unwrap();
        clone_row(
            c,
            "Sm2TiItem",
            "Sm2TiItem_id",
            seed,
            &transition,
            &format!(", Sm2TiTrack_id = '{last}', Start = '108018'"),
        );
        c.execute("INSERT INTO Sm2TiItem_Sm2TiTrack VALUES (?, ?, 'Items', 1)", [&last, &transition]).unwrap();
    });
    (picture, transition)
}

#[test]
fn shots_and_transitions_on_tracks_splice_did_not_import_stay() {
    let Some(fx) = fixture("past-the-limit", false) else { return };
    let (picture, transition) = with_a_65th_track(&fx);
    let project = fx.project();
    assert!(project["clips"].as_array().unwrap().iter().all(|c| c["resolveItemId"] != json!(picture)));
    let report = fx.save(&fx.payload(&project, "Untouched", true), Hooks::default()).unwrap();
    assert!(line(&report, "Clips deleted").is_none(), "{report}");
    let after = item_ids(&path_of(&report));
    assert!(after.contains(&picture) && after.contains(&transition), "{after:?}");
    assert_eq!(after, item_ids(&fx.db));
}

/// A transition on the first video track: `(start, duration)` in frames, listed first or last.
fn put_a_picture_transition(fx: &Fx, start: i64, first: bool) -> String {
    let id = new_id(9100);
    let v1 = fx.ids["v1"].as_str().unwrap().to_string();
    fx.change_seed(|c| {
        let seed = fx.ids["transition"].as_str().unwrap();
        clone_row(
            c,
            "Sm2TiItem",
            "Sm2TiItem_id",
            seed,
            &id,
            &format!(", Sm2TiTrack_id = '{v1}', Start = '{start}', Duration = '4', PrettyType = 'Cross Dissolve'"),
        );
        if first {
            c.execute("UPDATE Sm2TiItem_Sm2TiTrack SET DbIndex = DbIndex + 1 WHERE DbOwner = ?", [&v1]).unwrap();
        }
        let at: i64 = if first { 0 } else { 3 };
        c.execute("INSERT INTO Sm2TiItem_Sm2TiTrack VALUES (?, ?, 'Items', ?)", rusqlite::params![v1, id, at]).unwrap();
    });
    id
}

fn start_of(db: &Path, id: &str) -> Option<String> {
    let conn = Connection::open(db).unwrap();
    conn.query_row("SELECT Start FROM Sm2TiItem WHERE Sm2TiItem_id = ?", [id], |r| r.get(0)).ok()
}

/// A fade at the head of a clip, or at the foot of one, that nobody changed stays on a save, also
/// when the whole timeline's start moved.
#[test]
fn an_unchanged_fade_at_the_edge_of_a_clip_stays() {
    for (tag, start, first, moved) in [
        ("fade-in", 108000, true, false),
        ("fade-in-moved", 108000, true, true),
        ("fade-out", 108020, false, false),
        ("fade-out-moved", 108020, false, true),
    ] {
        let Some(fx) = fixture(tag, false) else { return };
        let id = put_a_picture_transition(&fx, start, first);
        let mut project = fx.project();
        let shift = if moved { 108000 } else { 0 };
        if moved {
            project["startTimecode"] = json!(216000);
        }
        let report = fx.save(&fx.payload(&project, "Untouched", true), Hooks::default()).unwrap();
        assert!(line(&report, "Transitions removed").is_none(), "{tag}: {report}");
        assert_eq!(start_of(&path_of(&report), &id), Some((start + shift).to_string()), "{tag}");
    }
}

fn links_in(db: &Path, id: &str) -> Vec<String> {
    items::links_of(&row_of(&Connection::open(db).unwrap(), id)).unwrap()
}

/// A sound track other than the one `sound` is on.
fn other_sound_track(c: &Connection, sound: &str) -> String {
    c.query_row(
        "SELECT t.Sm2TiTrack_id FROM Sm2TiTrack t, Sm2TiTrack o, Sm2TiItem i WHERE i.Sm2TiItem_id = ? AND \
         o.Sm2TiTrack_id = i.Sm2TiTrack_id AND t.Type = o.Type AND t.Sm2TiTrack_id <> o.Sm2TiTrack_id LIMIT 1",
        [sound],
        |r| r.get(0),
    )
    .unwrap()
}

fn row_of(conn: &Connection, id: &str) -> Row {
    let mut st = conn.prepare("SELECT * FROM Sm2TiItem WHERE Sm2TiItem_id = ?").unwrap();
    let names: Vec<String> = st.column_names().map(str::to_string).collect();
    st.query_row([id], |r| {
        let mut row = Row::new();
        for (i, n) in names.iter().enumerate() {
            row.insert(n.clone(), r.get::<_, rusqlite::types::Value>(i)?);
        }
        Ok(row)
    })
    .unwrap()
}

/// Deleting one half of a link leaves no link to nothing, whichever half goes.
#[test]
fn deleting_one_half_of_a_link_unlinks_the_other() {
    for (tag, delete_sound) in [("unlink-sound", true), ("unlink-picture", false)] {
        let Some(fx) = fixture(tag, false) else { return };
        let (picture, sound) = (fx.pictures()[2].clone(), fx.ids["sounds"][2].as_str().unwrap().to_string());
        assert_eq!(links_in(&fx.db, &picture), std::slice::from_ref(&sound));
        let mut project = fx.project();
        let (gone, kept) = if delete_sound { (&sound, &picture) } else { (&picture, &sound) };
        let all = project["clips"].as_array_mut().unwrap();
        all.retain(|c| c["resolveItemId"] != json!(gone));
        for c in all.iter_mut().filter(|c| c["resolveItemId"] == json!(kept)) {
            c.as_object_mut().unwrap().remove("linkGroup");
        }
        let report = fx.save(&fx.payload(&project, "Half", true), Hooks::default()).unwrap();
        let out = path_of(&report);
        assert!(!item_ids(&out).contains(gone), "{tag}");
        assert_eq!(links_in(&out, kept), Vec::<String>::new(), "{tag}: {report}");
    }
}

/// The reference's retime map for a clip at `speed`, made by its own fixture module.
fn retime_map(speed: f64) -> Vec<u8> {
    let code = format!(
        "import sys; sys.path.insert(0, sys.argv[1]); import resolve_fixtures as f; sys.stdout.buffer.write(f.retimed({speed}))"
    );
    let out = Command::new(if cfg!(windows) { "python" } else { "python3" })
        .args(["-c", &code])
        .arg(repo().join("tests"))
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
}

fn in_of(db: &Path, id: &str) -> Option<String> {
    let conn = Connection::open(db).unwrap();
    conn.query_row("SELECT \"In\" FROM Sm2TiItem WHERE Sm2TiItem_id = ?", [id], |r| r.get(0)).unwrap()
}

/// A slip (the in point changed, the length kept) of a clip whose retime map is an identity map of
/// any length is written; of a clip that is really retimed it is named, not dropped.
#[test]
fn a_slip_is_written_for_an_identity_map_and_named_for_a_retime() {
    let long_identity: Vec<u8> = std::iter::once(2u8).chain([0u8; 16]).collect();
    for (tag, map, written) in [("slip-identity", long_identity, true), ("slip-retimed", retime_map(2.0), false)] {
        let Some(fx) = fixture(tag, false) else { return };
        let item = fx.pictures()[0].clone();
        let before = in_of(&fx.db, &item);
        fx.change_seed(|c| {
            c.execute("UPDATE Sm2TiItem SET MediaTimemapBA = ? WHERE Sm2TiItem_id = ?", rusqlite::params![map, item])
                .unwrap();
        });
        let mut project = fx.project();
        let fps = project["fps"].as_f64().unwrap();
        let clip =
            project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["resolveItemId"] == json!(item)).unwrap();
        // Only the in point moves; a retimed clip is not asked for a speed change.
        clip["in"] = json!(clip["in"].as_f64().unwrap() + 1.0 / fps);
        let report = fx.save(&fx.payload(&project, "Slip", true), Hooks::default()).unwrap();
        let now = in_of(&path_of(&report), &item);
        if written {
            assert_ne!(now, before, "{report}");
            assert!(line(&report, "Changes to the in point").is_none(), "{report}");
        } else {
            assert_eq!(now, before);
            assert!(line(&report, "Changes to the in point of retimed").is_some(), "{report}");
        }
    }
}

/// Replace Clip puts new media on a clip that keeps its Resolve item: the save writes the new
/// media, not the old shot.
#[test]
fn a_clip_given_other_media_is_written_with_that_media() {
    let Some(fx) = fixture("replaced", false) else { return };
    let mut project = fx.project();
    let sound = fx.ids["sounds"][0].as_str().unwrap().to_string();
    let new = fx.dir.join("other.wav");
    std::fs::copy(&fx.snd, &new).unwrap();
    project["media"].as_array_mut().unwrap().push(json!({"id": "mnew", "name": "other.wav",
        "src": format!("file:{}", new.display()), "type": "audio"}));
    let clip =
        project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["resolveItemId"] == json!(sound)).unwrap();
    clip["mediaId"] = json!("mnew");
    let mut payload = fx.payload(&project, "Replaced", true);
    payload["allow"] = json!({"unverifiedMedia": true});
    let report = fx.save(&payload, Hooks::default()).unwrap();
    let conn = Connection::open(path_of(&report)).unwrap();
    let paths: Vec<Option<String>> = conn
        .prepare("SELECT MediaFilePath FROM Sm2TiItem WHERE DbType = 'Sm2TiAudioClip' ORDER BY Start")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(paths.iter().flatten().any(|p| p.ends_with("other.wav")), "{paths:?} {report}");
}

/// Two different local sounds with one name, mapped to one folder of Resolve, are two takes in one
/// place: refused with both named, before anything is written.
#[test]
fn two_files_that_map_to_one_name_are_refused() {
    let Some(fx) = fixture("same-name", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let (one, two) = (fx.dir.join("roll1"), fx.dir.join("roll2"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    std::fs::copy(&fx.snd, one.join("same.wav")).unwrap();
    let mut other = std::fs::read(&fx.snd).unwrap();
    *other.last_mut().unwrap() ^= 0x55;
    std::fs::write(two.join("same.wav"), other).unwrap();
    for (n, dir) in [&one, &two].into_iter().enumerate() {
        project["media"].as_array_mut().unwrap().push(json!({"id": format!("take{n}"), "name": "same.wav",
            "src": format!("file:{}", dir.join("same.wav").display()), "type": "audio"}));
        project["clips"].as_array_mut().unwrap().push(json!({"id": format!("n{n}"), "type": "audio", "track": -2,
            "start": n as f64, "duration": 15.0 / fps, "in": 0, "mediaId": format!("take{n}"), "speed": 1}));
    }
    let payload = |second: &str| {
        let mut p = fx.payload(&project, "Takes", true);
        p["allow"] = json!({"unverifiedMedia": true});
        p["pathMap"] = json!([
            {"from": one.to_string_lossy(), "to": "E:\\Sound"},
            {"from": two.to_string_lossy(), "to": second},
        ]);
        p
    };
    let before = fx.tree();
    let e = fx.save(&payload("E:\\SOUND\\"), Hooks::default()).unwrap_err();
    assert!(
        e.message.contains("Two different files") && e.message.contains("roll1") && e.message.contains("roll2"),
        "{e:?}"
    );
    assert_eq!(fx.tree(), before);
    // The control: another folder in Resolve is another place.
    assert_eq!(fx.save(&payload("E:\\Sound2"), Hooks::default()).unwrap()["written"], json!(true));
}

/// A new file that would be saved at the path of a file the project already holds is refused too.
#[test]
fn a_new_file_that_maps_to_a_pool_path_is_refused() {
    let Some(fx) = fixture("pool-path", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let other = fx.dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut bytes = std::fs::read(&fx.snd).unwrap();
    *bytes.last_mut().unwrap() ^= 0x55;
    std::fs::write(other.join("snd.wav"), bytes).unwrap();
    project["media"].as_array_mut().unwrap().push(json!({"id": "take", "name": "snd.wav",
        "src": format!("file:{}", other.join("snd.wav").display()), "type": "audio"}));
    project["clips"].as_array_mut().unwrap().push(json!({"id": "n", "type": "audio", "track": -2, "start": 0.0,
        "duration": 15.0 / fps, "in": 0, "mediaId": "take", "speed": 1}));
    let mut payload = fx.payload(&project, "Pool path", true);
    payload["allow"] = json!({"unverifiedMedia": true});
    payload["pathMap"] = json!([{"from": other.to_string_lossy(), "to": "E:\\Show"}]);
    let before = fx.tree();
    let e = fx.save(&payload, Hooks::default()).unwrap_err();
    assert!(e.message.contains("the path of the media"), "{e:?}");
    assert_eq!(fx.tree(), before);
}

/// The very file a pool item plays, brought in once more, is no clash.
#[test]
fn a_file_the_project_already_holds_can_be_added_again() {
    let Some(fx) = fixture("pool-again", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    project["media"].as_array_mut().unwrap().push(json!({"id": "take", "name": "snd.wav",
        "src": format!("file:{}", fx.snd.display()), "type": "audio"}));
    project["clips"].as_array_mut().unwrap().push(json!({"id": "n", "type": "audio", "track": -2, "start": 0.0,
        "duration": 15.0 / fps, "in": 0, "mediaId": "take", "speed": 1}));
    let mut payload = fx.payload(&project, "Again", true);
    payload["allow"] = json!({"unverifiedMedia": true});
    payload["pathMap"] = json!([{"from": fx.snd.parent().unwrap().to_string_lossy(), "to": "E:\\Show"}]);
    assert_eq!(fx.save(&payload, Hooks::default()).unwrap()["written"], json!(true));
}

/// The path of a pool item whose own file is not known here (it is offline, or only used in another
/// timeline): what Resolve knows of it tells another take from the same file, and what is taken to be
/// the same file is said.
#[test]
fn a_file_at_the_path_of_an_offline_pool_item_is_compared_with_what_resolve_knows() {
    let Some(fx) = fixture("pool-offline", false) else { return };
    let fps = fx.project()["fps"].as_f64().unwrap();
    let other = fx.dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let save = |name: &str, kind: &str| {
        let mut project = fx.project();
        for m in project["media"].as_array_mut().unwrap() {
            if m["path"] == "E:\\Show\\snd.wav" {
                (m["src"], m["offline"]) = (json!(""), json!(true));
            }
        }
        project["media"].as_array_mut().unwrap().push(json!({"id": "take", "name": "snd.wav",
            "src": format!("file:{}", other.join("snd.wav").display()), "type": kind}));
        let track = if kind == "audio" { -2 } else { 2 };
        project["clips"].as_array_mut().unwrap().push(json!({"id": "n", "type": kind, "track": track, "start": 0.0,
            "duration": 15.0 / fps, "in": 0, "mediaId": "take", "speed": 1}));
        let mut payload = fx.payload(&project, name, true);
        payload["allow"] = json!({"unverifiedMedia": true, "unprovenMedia": true});
        payload["pathMap"] = json!([{"from": other.to_string_lossy(), "to": "E:\\Show"}]);
        fx.save(&payload, Hooks::default())
    };
    let take = |seconds: f64| {
        let bytes = std::fs::read(&fx.snd).unwrap();
        let rate = u32::from_le_bytes(bytes[28..32].try_into().unwrap()) as f64;
        let mut long = bytes.clone();
        // (Longer by silence, with the lengths in the header to match.)
        let more = ((seconds * rate) as usize) & !7;
        long.extend(std::iter::repeat_n(0u8, more));
        let data = long.windows(4).position(|w| w == b"data").unwrap();
        let riff = (long.len() - 8) as u32;
        let held = (long.len() - data - 8) as u32;
        long[4..8].copy_from_slice(&riff.to_le_bytes());
        long[data + 4..data + 8].copy_from_slice(&held.to_le_bytes());
        std::fs::write(other.join("snd.wav"), long).unwrap();
        save(&format!("Offline {seconds}"), "audio")
    };
    let report = take(0.0).expect("saves");
    let l = line(&report, "New files at the path of media").unwrap_or_else(|| panic!("it is said: {report}"));
    assert!(l["examples"][0].as_str().unwrap().contains("E:\\Show\\snd.wav"), "{l}");
    let e = take(3.0).expect_err("another take");
    assert!(e.message.contains("the path of the media"), "{e:?}");
    // A picture is not the sound, whatever it is called.
    std::fs::copy(&fx.pic, other.join("snd.wav")).unwrap();
    let e = save("Picture", "video").expect_err("a picture");
    assert!(e.message.contains("the path of the media"), "{e:?}");
}

/// A generator has no media: footage put in its place is a new shot, never the generator kept
/// without a word. (Whether a file Resolve does not hold is written or refused hangs on what this
/// FFmpeg says of it; the report names it either way.)
#[test]
fn footage_in_the_place_of_a_generator_is_not_the_generator() {
    let Some(fx) = fixture("generator", false) else { return };
    let id = fx.pictures()[0].clone();
    fx.change_seed(|c| {
        c.execute(
            "UPDATE Sm2TiItem SET DbType = 'Sm2TiGenerator', PrettyType = 'Solid Color', MediaRef = NULL, \
             MediaFilePath = NULL WHERE Sm2TiItem_id = ?",
            [&id],
        )
        .unwrap();
    });
    let mut project = fx.project();
    let new = fx.dir.join("new.mov");
    std::fs::copy(&fx.pic, &new).unwrap();
    let all = project["media"].as_array_mut().unwrap();
    let pool = all.iter().find(|m| m["path"] == "E:\\Show\\pic.mov").unwrap()["id"].clone();
    all.push(json!({"id": "mnew", "name": "new.mov", "src": format!("file:{}", new.display()), "type": "video"}));
    for (name, media) in [("Pool", pool), ("New", json!("mnew"))] {
        let mut p = project.clone();
        let clip = p["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["resolveItemId"] == json!(id)).unwrap();
        assert!(clip["nativeUnsupported"].as_str().unwrap().contains("generator"), "{clip}");
        clip["mediaId"] = media;
        clip.as_object_mut().unwrap().remove("nativeUnsupported");
        let mut payload = fx.payload(&p, name, true);
        payload["allow"] = json!({"unverifiedMedia": true});
        let report = fx.save(&payload, Hooks::default()).unwrap();
        let conn = Connection::open(path_of(&report)).unwrap();
        let of = |kind: &str| -> i64 {
            conn.query_row("SELECT count(*) FROM Sm2TiItem WHERE DbType = ?", [kind], |r| r.get(0)).unwrap()
        };
        assert_eq!(of("Sm2TiGenerator"), 0, "{name}: {report}");
        assert!(name == "New" || of("Sm2TiVideoClip") == 3, "{name}: {report}");
        assert_eq!(report.to_string().contains("new.mov"), name == "New", "{report}");
    }
}

/// A picture with two sounds that loses one of them stays linked to the other, and to nothing that
/// is gone.
#[test]
fn a_link_of_three_that_loses_one_keeps_the_other_two() {
    let Some(fx) = fixture("three", false) else { return };
    let picture = fx.pictures()[2].clone();
    let sound = fx.ids["sounds"][2].as_str().unwrap().to_string();
    let second = new_id(77);
    fx.change_seed(|c| {
        // A second sound under the same picture, on the other sound track, linked to it.
        let track = other_sound_track(c, &sound);
        clone_row(c, "Sm2TiItem", "Sm2TiItem_id", &sound, &second, &format!(", Sm2TiTrack_id = '{track}'"));
        c.execute("INSERT INTO Sm2TiItem_Sm2TiTrack VALUES (?, ?, 'Items', 90)", [&track, &second]).unwrap();
        for (item, partners) in [(&picture, vec![sound.clone(), second.clone()]), (&second, vec![picture.clone()])] {
            let blob = items::relink(&row_of(c, item), &partners).unwrap();
            c.execute("UPDATE Sm2TiItem SET FieldsBlob = ? WHERE Sm2TiItem_id = ?", rusqlite::params![blob, item])
                .unwrap();
        }
    });
    let mut project = fx.project();
    let held = |p: &Json| p["clips"].as_array().unwrap().iter().filter(|c| !c["linkGroup"].is_null()).count();
    let before = held(&project);
    let all = project["clips"].as_array_mut().unwrap();
    let count = all.len();
    all.retain(|c| c["resolveItemId"] != json!(second));
    assert_eq!(all.len(), count - 1);
    assert_eq!(held(&project), before - 1, "the three were one group");
    let report = fx.save(&fx.payload(&project, "Two of three", true), Hooks::default()).unwrap();
    let out = path_of(&report);
    assert!(!item_ids(&out).contains(&second));
    assert_eq!(links_in(&out, &picture), std::slice::from_ref(&sound), "{report}");
    assert_eq!(links_in(&out, &sound), std::slice::from_ref(&picture));
}

/// A dissolve between two shots goes with either of them: it does not become a fade of the other.
#[test]
fn a_dissolve_that_lost_a_shot_does_not_stay_as_a_fade() {
    for (tag, gone) in [("lost-out", 0), ("lost-in", 1)] {
        let Some(fx) = fixture(tag, false) else { return };
        // Over the cut between the first two pictures, all of it on the side that stays.
        let project = fx.project();
        let fps = project["fps"].as_f64().unwrap();
        let ids = [fx.pictures()[0].clone(), fx.pictures()[1].clone()];
        let second = project["clips"].as_array().unwrap().iter().find(|c| c["resolveItemId"] == json!(ids[1])).unwrap();
        let cut = 108000 + (second["start"].as_f64().unwrap() * fps).round() as i64;
        let id = put_a_picture_transition(&fx, if gone == 0 { cut } else { cut - 4 }, true);
        let mut project = fx.project();
        project["clips"].as_array_mut().unwrap().retain(|c| c["resolveItemId"] != json!(ids[gone]));
        let report = fx.save(&fx.payload(&project, "Lost", true), Hooks::default()).unwrap();
        assert_eq!(start_of(&path_of(&report), &id), None, "{tag}: {report}");
    }
}

/// A wipe (or any picture transition style that is not written) is named in the report.
#[test]
fn a_wipe_is_named_in_the_report() {
    let Some(fx) = fixture("wipe", false) else { return };
    let mut project = fx.project();
    let fps = project["fps"].as_f64().unwrap();
    let second = fx.pictures()[1].clone();
    let clip =
        project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["resolveItemId"] == json!(second)).unwrap();
    clip["transition"] = json!("wipe");
    clip["transitionDuration"] = json!(6.0 / fps);
    clip["transitionBefore"] = json!(3.0 / fps);
    let report = fx.save(&fx.payload(&project, "Wipe", true), Hooks::default()).unwrap();
    let l = line(&report, "Picture transitions other than").expect("the wipe is named");
    assert_eq!(l["status"], json!("not written"));
    assert!(l["examples"][0].as_str().unwrap().contains("(wipe)"), "{l}");
}

/// A shot disabled in Resolve opens in the editor with its own opacity; saved back, that is not an
/// opacity change (a save never writes Resolve's opacity, so it stays as it was).
#[test]
fn a_disabled_shot_with_its_own_opacity_saves_without_an_opacity_change() {
    let Some(fx) = fixture("disabled-opacity", false) else { return };
    let picture = fx.pictures()[0].clone();
    fx.change_seed(|c| {
        c.execute("UPDATE Sm2TiItem SET Flags = 2 WHERE Sm2TiItem_id = ?", [&picture]).unwrap();
    });
    let mut project = fx.project();
    let clip =
        project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["resolveItemId"] == json!(picture)).unwrap();
    assert_eq!((clip["enabled"].clone(), clip["opacity"].clone()), (json!(false), json!(0)));
    // As the editor opens it: disabled, at the opacity it had.
    clip["opacity"] = json!(100);
    let report = fx.save(&fx.payload(&project, "Disabled", true), Hooks::default()).unwrap();
    assert!(line(&report, "Opacity changes").is_none(), "{report}");
    // The reference's own opening (transparent) is no change either.
    project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["resolveItemId"] == json!(picture)).unwrap()["opacity"] =
        json!(0);
    let report = fx.save(&fx.payload(&project, "Disabled again", true), Hooks::default()).unwrap();
    assert!(line(&report, "Opacity changes").is_none(), "{report}");
}

// --------------------------------------------------------------------------- grades, Fusion and the mixer

mod work {
    use super::*;
    use splice_nleprojects::resolve::blobs::{Kd, Pb};
    use splice_nleprojects::resolve::codec::{KD_BYTES, PbField, kd_encode, kd_entry, pb_encode, pbb, pbi};
    use splice_nleprojects::resolve::importer::for_native;
    use std::io::Write;

    fn message(fields: &[PbField]) -> Vec<u8> {
        pb_encode(fields).unwrap()
    }

    /// The body of a grade: each node a list of numbered values of its primaries, the last one with
    /// a LUT.
    fn grade(nodes: &[&[(u64, f32)]], lut: Option<&str>) -> Vec<u8> {
        let mut graph = Vec::new();
        for (i, values) in nodes.iter().enumerate() {
            let mut params: Vec<PbField> = values
                .iter()
                .map(|(id, v)| {
                    let v = message(&[(1, 5, Pb::Bytes(v.to_le_bytes().to_vec()))]);
                    pbb(3, message(&[pbi(1, *id), pbb(2, v)]))
                })
                .collect();
            if let Some(lut) = lut.filter(|_| i + 1 == nodes.len()) {
                params.push(pbb(3, message(&[pbi(1, 0x8600_00a1), pbb(2, message(&[pbb(5, lut.into())]))])));
            }
            let state = message(&[pbb(2, message(&params))]);
            let corrector = message(&[pbi(1, 1), pbi(3, 1), pbb(6, state)]);
            graph.push(pbb(7, message(&[pbi(1, i as u64 + 1), pbi(7, 1), pbb(9, message(&[pbb(1, corrector)]))])));
            if i > 0 {
                graph.push(pbb(8, message(&[pbi(1, i as u64), pbi(3, i as u64 + 1)])));
            }
        }
        [vec![0x80], message(&[pbb(1, message(&graph))])].concat()
    }

    fn compressed(data: &[u8], size: [u8; 4]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(data).unwrap();
        [size.to_vec(), z.finish().unwrap()].concat()
    }

    fn dict(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let entries: Vec<_> = entries.iter().map(|(k, v)| kd_entry(k, KD_BYTES, Kd::Bytes(Some(v.clone())))).collect();
        kd_encode(&entries).unwrap()
    }

    fn composition(tools: &str) -> Vec<u8> {
        let size = (tools.len() as u32).to_le_bytes();
        let entry = [b"Composition { }\0".to_vec(), compressed(tools.as_bytes(), size)].concat();
        let held = dict(&[("0_data", entry)]);
        compressed(&held, (held.len() as u32).to_be_bytes())
    }

    /// The mixer of two mono tracks: the first at -6 dB, on solo in the mixer, with a compressor.
    fn mixer() -> Vec<u8> {
        let record = |item: u32, v: [i32; 2]| -> Vec<u8> {
            let head = [1, item, 2].into_iter().flat_map(u32::to_le_bytes);
            head.chain(v.into_iter().flat_map(i32::to_le_bytes)).collect()
        };
        let mut out = vec![0; 16];
        out.extend(record(0x1, [-60, 0]));
        (2..17).for_each(|item| out.extend(record(item, [0, 0])));
        out.extend(record(0x11, [1, 0]));
        out.extend([0xff; 32]);
        out.extend(
            [1u32, 0xbc, 2, 1, u32::from(b'A'), 1, u32::from(b'B')]
                .into_iter()
                .enumerate()
                .flat_map(|(i, v)| v.to_le_bytes()[..if i == 4 || i == 6 { 1 } else { 4 }].to_vec()),
        );
        for (item, v) in
            [(0x458, [1, 2]), (0xdf, [0, 0]), (0x400, [1, 1]), (0x10c, [1, 0]), (0x10d, [30, 0]), (0x10e, [-200, 0])]
        {
            out.extend(record(item, v));
        }
        out.extend([0xff; 16]);
        compressed(&out, (out.len() as u32).to_be_bytes())
    }

    const TITLE: &str = r#"{ Text1 = TextPlus { Inputs = { StyledText = Input { Value = "Ann Example", }, Font = Input { Value = "Open Sans", }, Size = Input { Value = 0.05, }, Center = Input { Value = { 0.5, 0.2 }, }, } }, Glow1 = SoftGlow { }, }"#;

    fn work_id(n: u32) -> String {
        format!("aa{n:06x}-5eed-4000-8000-{n:012x}")
    }

    /// The seed as Resolve lays grades and compositions out: the first picture is graded and has a
    /// composition, the second is a Fusion title, the third has a version that corrects nothing.
    fn worked(tag: &str) -> Option<Fx> {
        let fx = fixture(tag, false)?;
        let pictures = fx.pictures();
        fx.change_seed(|c| {
            c.execute_batch(
                r#"DROP TABLE "ListMgt::LmVersionTable";
                CREATE TABLE "ListMgt::LmVersionTable" ("ListMgt::LmVersionTable_id" uuid PRIMARY KEY, DbType text,
                    VerType text, pRemoteTable uuid, pActive uuid, Sm2TiItem_id uuid, Sm2MpMedia_id uuid, FieldsBlob BLOB);
                CREATE TABLE "ListMgt::LmVersion" ("ListMgt::LmVersion_id" uuid PRIMARY KEY, DbType text, Name text,
                    "Gallery::GyStill_id" uuid, HasCorrection boolean, Body BLOB, "ListMgt::LmVersionTable_id" uuid);
                CREATE TABLE "ListMgt::LmVersion_ListMgt::LmVersionTable" (DbOwner uuid, DbAssociate uuid,
                    DbPropertyName text, DbIndex integer, PRIMARY KEY (DbOwner, DbPropertyName, DbIndex));
                CREATE TABLE Sm2TiCompositionTable (Sm2TiCompositionTable_id uuid PRIMARY KEY, DbType text,
                    FieldsBlob BLOB, CompositionBA BLOB, ActiveCompositionIdx integer, Sm2TiItem_id uuid);"#,
            )
            .unwrap();
            // Two versions, of which the second is in use.
            let plain: &[(u64, f32)] = &[(0x0600_0005, 0.5)];
            let graded: &[&[(u64, f32)]] = &[&[(0x0600_0005, 1.2)], &[(0x0600_001d, 1.5), (0x8600_00c1, 1.3)]];
            for (n, (item, versions)) in
                [
                    (0, vec![(1, grade(&[plain], None)), (1, grade(graded, Some("Looks\\Warm.cube")))]),
                    (2, vec![(0, grade(&[plain], None))]),
                ]
                .into_iter()
                .enumerate()
            {
                let table = work_id(100 * (n as u32 + 1));
                let active = work_id(100 * (n as u32 + 1) + versions.len() as u32);
                c.execute(
                    r#"INSERT INTO "ListMgt::LmVersionTable" VALUES (?, 'ListMgt::LmVersionTable', '0', NULL, ?, ?, NULL, x'01')"#,
                    [&table, &active, &pictures[item]],
                )
                .unwrap();
                c.execute("UPDATE Sm2TiItem SET pLmVerTable = ? WHERE Sm2TiItem_id = ?", [&table, &pictures[item]]).unwrap();
                for (v, (corrects, body)) in versions.into_iter().enumerate() {
                    let version = work_id(100 * (n as u32 + 1) + v as u32 + 1);
                    c.execute(
                        r#"INSERT INTO "ListMgt::LmVersion" VALUES (?, 'ListMgt::LmVersion', 'Version', NULL, ?, ?, ?)"#,
                        rusqlite::params![version, corrects, body, table],
                    )
                    .unwrap();
                    c.execute(
                        r#"INSERT INTO "ListMgt::LmVersion_ListMgt::LmVersionTable" VALUES (?, ?, 'Locals', ?)"#,
                        rusqlite::params![table, version, v as i64],
                    )
                    .unwrap();
                }
            }
            for (n, tools) in ["{ MediaIn1 = MediaIn { }, Blur1 = Blur { }, }", TITLE].into_iter().enumerate() {
                let table = work_id(500 + n as u32);
                c.execute(
                    "INSERT INTO Sm2TiCompositionTable VALUES (?, 'Sm2TiCompositionTable', x'01', ?, 0, ?)",
                    rusqlite::params![table, composition(tools), pictures[n]],
                )
                .unwrap();
                c.execute("UPDATE Sm2TiItem SET CompositionTable = ? WHERE Sm2TiItem_id = ?", [&table, &pictures[n]]).unwrap();
            }
            c.execute(
                "UPDATE Sm2TiItem SET PrettyType = 'Fusion Title', Name = 'Text+', MediaRef = NULL, MediaFilePath = NULL
                 WHERE Sm2TiItem_id = ?",
                [&pictures[1]],
            )
            .unwrap();
            let fields: Vec<u8> = c.query_row("SELECT FieldsBlob FROM Sm2Sequence", [], |r| r.get(0)).unwrap();
            let mut fields = splice_nleprojects::resolve::codec::kd_decode(&fields, "the sequence").unwrap();
            fields.push(kd_entry("FLStudioModelBA", KD_BYTES, Kd::Bytes(Some(mixer()))));
            c.execute("UPDATE Sm2Sequence SET FieldsBlob = ?", [kd_encode(&fields).unwrap()]).unwrap();
        });
        Some(fx)
    }

    /// Opened as the editor opens it, and as it hands it back to a save.
    fn edited(fx: &Fx) -> (Json, Json) {
        let read = for_native(|| fx.project());
        let taken = splice_model::migrate::import_reference(&read, Default::default()).unwrap().valid().unwrap();
        let mut project = splice_model::migrate::export_reference(&taken);
        project["resolveSource"] = read["resolveSource"].clone();
        (read, project)
    }

    fn not_written(report: &Json) -> Vec<String> {
        let lines = report["lines"].as_array().unwrap().iter();
        lines.filter(|l| l["status"] == writer::NOT_WRITTEN).map(|l| l["what"].as_str().unwrap().to_string()).collect()
    }

    fn one<T: rusqlite::types::FromSql>(c: &Connection, sql: &str, id: &str) -> T {
        c.query_row(sql, [id], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql} {id}: {e}"))
    }

    #[test]
    fn they_open_in_the_editor_and_are_untouched_by_a_save() {
        let Some(fx) = worked("work-open") else { return };
        let (read, project) = edited(&fx);
        let pictures: Vec<&Json> = read["clips"].as_array().unwrap().iter().filter(|c| c["type"] != "audio").collect();
        let color = &pictures[0]["color"];
        assert_eq!(color["saturation"], 120.0);
        assert_eq!(color["secondaries"][0]["correction"]["contrast"], 130.0);
        assert_eq!(pictures[0]["resolveLut"], "Looks\\Warm.cube");
        assert_eq!((&pictures[1]["type"], &pictures[1]["title"]), (&json!("title"), &json!("Ann Example")));
        assert_eq!(pictures[1]["titleStyle"]["y"], 80.0);
        assert_eq!(pictures[2]["color"], json!({}));
        assert_eq!(read["trackMix"]["-1"]["gain"], 50.119);
        assert_eq!(read["trackMix"]["-1"]["solo"], true);
        assert_eq!(read["trackMix"]["-1"]["fx"]["comp"]["threshold"], -26.0);
        let said = read["compatibilityWarnings"].to_string();
        for words in [
            "Fusion composition is not shown (Blur)",
            "opens as a Splice title",
            "grade opens as Splice’s own",
            "has automation",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        assert!(!said.contains("could not be read") && !said.contains("track flags"), "{said}");

        // The reference reads the same project as it always did.
        let plain = fx.project();
        let said = plain["compatibilityWarnings"].to_string();
        assert!(
            said.contains("grade (nodes and versions) is not imported") && said.contains("Fairlight mixer settings")
        );
        assert!(plain.get("trackMix").is_none() && plain["clips"][0]["color"] == json!({}));

        let report = fx.save(&fx.payload(&project, "Same", true), Hooks::default()).unwrap();
        assert_eq!(not_written(&report), Vec::<String>::new(), "{report}");
        assert_eq!(item_ids(&path_of(&report)), item_ids(&fx.db));
    }

    #[test]
    fn a_cut_clip_keeps_its_grade_and_composition_on_both_sides() {
        let Some(fx) = worked("work-cut") else { return };
        let (_, mut project) = edited(&fx);
        let first = fx.pictures()[0].clone();
        let fps = project["fps"].as_f64().unwrap();
        let clips = project["clips"].as_array_mut().unwrap();
        let at = clips.iter().position(|c| c["resolveItemId"] == json!(first)).unwrap();
        let mut second = clips[at].clone();
        clips[at]["duration"] = json!(4.0 / fps);
        for (key, by) in [("start", 4.0), ("in", 4.0)] {
            second[key] = json!(second[key].as_f64().unwrap() + by / fps);
        }
        second["duration"] = json!(6.0 / fps);
        second["id"] = json!("piece");
        clips.push(second);
        let report = fx.save(&fx.payload(&project, "Cut", true), Hooks::default()).unwrap();
        assert!(line(&report, "Color page grades of cut and copied clips (each").is_some(), "{report}");
        assert!(line(&report, "Fusion compositions of cut and copied clips (each").is_some(), "{report}");
        assert!(!not_written(&report).iter().any(|w| w.contains("color") || w.contains("corrections")), "{report}");

        let db = path_of(&report);
        let before = item_ids(&fx.db);
        let new: Vec<String> = item_ids(&db).into_iter().filter(|i| !before.contains(i)).collect();
        let [new] = &new[..] else { panic!("{new:?}") };
        let c = Connection::open(&db).unwrap();
        let versions = r#"SELECT group_concat(hex(Body) || HasCorrection || Name, ',') FROM (SELECT v.* FROM "ListMgt::LmVersion" v
            JOIN "ListMgt::LmVersion_ListMgt::LmVersionTable" l ON l.DbAssociate = v."ListMgt::LmVersion_id"
            JOIN Sm2TiItem i ON i.pLmVerTable = l.DbOwner AND i.pLmVerTable = v."ListMgt::LmVersionTable_id"
            WHERE i.Sm2TiItem_id = ? ORDER BY l.DbIndex)"#;
        assert_eq!(one::<String>(&c, versions, new), one::<String>(&c, versions, &first));
        let active = r#"SELECT hex(v.Body) FROM Sm2TiItem i JOIN "ListMgt::LmVersionTable" t ON t."ListMgt::LmVersionTable_id" = i.pLmVerTable
            AND t.Sm2TiItem_id = i.Sm2TiItem_id JOIN "ListMgt::LmVersion" v ON v."ListMgt::LmVersion_id" = t.pActive WHERE i.Sm2TiItem_id = ?"#;
        assert_eq!(one::<String>(&c, active, new), one::<String>(&c, active, &first));
        let composition = "SELECT hex(t.CompositionBA) FROM Sm2TiItem i JOIN Sm2TiCompositionTable t
            ON t.Sm2TiCompositionTable_id = i.CompositionTable AND t.Sm2TiItem_id = i.Sm2TiItem_id WHERE i.Sm2TiItem_id = ?";
        assert_eq!(one::<String>(&c, composition, new), one::<String>(&c, composition, &first));
        // Rows of its own, so that a change of one in Resolve is not a change of the other.
        assert_eq!(one::<i64>(&c, r#"SELECT count(*) FROM "ListMgt::LmVersion" WHERE ? <> ''"#, "x"), 5);
        assert_ne!(
            one::<String>(&c, "SELECT pLmVerTable FROM Sm2TiItem WHERE Sm2TiItem_id = ?", new),
            one::<String>(&c, "SELECT pLmVerTable FROM Sm2TiItem WHERE Sm2TiItem_id = ?", &first)
        );
    }

    /// A grade that names something else of the project (a still, a shared version) is not copied.
    #[test]
    fn a_grade_that_is_shared_is_named_and_not_copied() {
        let Some(fx) = worked("work-shared") else { return };
        let still = work_id(900);
        fx.change_seed(|c| {
            c.execute(r#"UPDATE "ListMgt::LmVersion" SET "Gallery::GyStill_id" = ?"#, [&still]).unwrap();
        });
        let (_, mut project) = edited(&fx);
        let first = fx.pictures()[0].clone();
        let clips = project["clips"].as_array_mut().unwrap();
        let mut copy = clips.iter().find(|c| c["resolveItemId"] == json!(first)).unwrap().clone();
        copy["id"] = json!("copy");
        copy["track"] = json!(2);
        clips.push(copy);
        let report = fx.save(&fx.payload(&project, "Shared", true), Hooks::default()).unwrap();
        assert!(line(&report, "Color page grades of cut and copied clips that other parts").is_some(), "{report}");
        assert!(line(&report, "Splice color adjustments").is_some(), "{report}");
        assert!(line(&report, "Fusion compositions of cut and copied clips (each").is_some(), "{report}");
    }

    #[test]
    fn what_is_changed_in_splice_is_named_and_a_moved_title_is_moved() {
        let Some(fx) = worked("work-changed") else { return };
        let (_, mut project) = edited(&fx);
        let pictures = fx.pictures();
        let fps = project["fps"].as_f64().unwrap();
        for c in project["clips"].as_array_mut().unwrap() {
            if c["resolveItemId"] == json!(pictures[0]) {
                // The whole grade taken off.
                c["color"] = json!({});
            }
            if c["resolveItemId"] == json!(pictures[1]) {
                c["title"] = json!("Ann B. Example");
                c["duration"] = json!(6.0 / fps);
            }
        }
        project["trackMix"]["-1"]["gain"] = json!(80);
        let report = fx.save(&fx.payload(&project, "Changed", true), Hooks::default()).unwrap();
        for words in [
            "Splice color adjustments",
            "Splice secondary corrections",
            "The text, look and place of Fusion titles changed in Splice",
            "Track mixer gain",
        ] {
            assert!(line(&report, words).is_some(), "{words}: {report}");
        }
        assert!(line(&report, "Titles and other Splice-only clips").is_none(), "{report}");
        let c = Connection::open(path_of(&report)).unwrap();
        assert_eq!(one::<String>(&c, "SELECT Duration FROM Sm2TiItem WHERE Sm2TiItem_id = ?", &pictures[1]), "6");
    }

    /// The LUT a grade ends in, as the editor opens it, is not a change; its strength is, and so is
    /// taking it off. So is moving a title.
    #[test]
    fn a_lut_and_a_titles_place_are_named_once_they_change() {
        let Some(fx) = worked("work-lut") else { return };
        let (_, project) = edited(&fx);
        let pictures = fx.pictures();
        let saved = |name: &str, change: &dyn Fn(&mut Json, &mut Json)| {
            let mut project = project.clone();
            let clips = project["clips"].as_array_mut().unwrap();
            let at = |id: &str| clips.iter().position(|c| c["resolveItemId"] == json!(id)).unwrap();
            let (first, title) = (at(&pictures[0]), at(&pictures[1]));
            let mut graded = clips[first].clone();
            graded["color"]["lut"] = json!({"title": "Warm"});
            graded["resolveLutLoaded"] = json!("Warm");
            change(&mut graded, &mut clips[title]);
            clips[first] = graded;
            fx.save(&fx.payload(&project, name, true), Hooks::default()).unwrap()
        };
        let report = saved("Loaded", &|_, _| {});
        assert_eq!(not_written(&report), Vec::<String>::new(), "{report}");
        for (name, change) in [
            ("Dimmed", (|c, _| c["color"]["lutIntensity"] = json!(40)) as fn(&mut Json, &mut Json)),
            ("Off", |c, _| c["color"]["lut"] = Json::Null),
            ("Other", |c, _| c["color"]["lut"]["title"] = json!("Cold")),
        ] {
            assert_eq!(not_written(&saved(name, &change)), ["Splice LUTs (Resolve grades are not written)"], "{name}");
        }
        // (The file has another name than the grade gives it: a link.)
        let report = saved("Linked", &|c, _| {
            c["color"]["lut"]["title"] = json!("warm-v2");
            c["resolveLutLoaded"] = json!("warm-v2");
        });
        assert_eq!(not_written(&report), Vec::<String>::new(), "{report}");
        let report = saved("Moved", &|_, title| title["transform"]["x"] = json!(20));
        assert!(not_written(&report)[0].starts_with("The text, look and place of Fusion titles changed"), "{report}");
    }

    /// A project from before grades, the mixer and Fusion titles opened in Splice is still saved as
    /// it was: what it does not have was not taken off, and its placeholder is the title.
    #[test]
    fn a_project_from_before_is_saved_as_it_was() {
        let Some(fx) = worked("work-before") else { return };
        let mut project = fx.project();
        assert!(project["resolveSource"].get("work").is_none());
        let title = fx.pictures()[1].clone();
        let fps = project["fps"].as_f64().unwrap();
        let report = fx.save(&fx.payload(&project, "Same", true), Hooks::default()).unwrap();
        assert_eq!(not_written(&report), Vec::<String>::new(), "{report}");
        assert_eq!(item_ids(&path_of(&report)), item_ids(&fx.db));
        for c in project["clips"].as_array_mut().unwrap() {
            if c["resolveItemId"] == json!(title) {
                c["duration"] = json!(5.0 / fps);
            }
        }
        let report = fx.save(&fx.payload(&project, "Trimmed", true), Hooks::default()).unwrap();
        assert_eq!(not_written(&report), Vec::<String>::new(), "{report}");
        let c = Connection::open(path_of(&report)).unwrap();
        assert_eq!(one::<String>(&c, "SELECT Duration FROM Sm2TiItem WHERE Sm2TiItem_id = ?", &title), "5");
    }

    /// A row that is not the copy that was meant fails the save's own check.
    #[test]
    fn a_copy_that_is_not_the_grade_fails_the_self_check() {
        let Some(fx) = worked("work-check") else { return };
        let (_, mut project) = edited(&fx);
        let first = fx.pictures()[0].clone();
        let clips = project["clips"].as_array_mut().unwrap();
        let mut copy = clips.iter().find(|c| c["resolveItemId"] == json!(first)).unwrap().clone();
        copy["id"] = json!("copy");
        copy["track"] = json!(2);
        clips.push(copy);
        let payload = fx.payload(&project, "Checked", true);
        for sql in [
            r#"UPDATE "ListMgt::LmVersion" SET Body = x'80' WHERE rowid = (SELECT max(rowid) FROM "ListMgt::LmVersion")"#,
            r#"UPDATE "ListMgt::LmVersion" SET Body = x'80' WHERE rowid = 1"#,
            r#"UPDATE Sm2TiCompositionTable SET CompositionBA = NULL WHERE rowid = 1"#,
            r#"UPDATE Sm2TiItem SET pLmVerTable = NULL WHERE rowid = (SELECT max(rowid) FROM Sm2TiItem)"#,
            r#"UPDATE Sm2TiItem SET CompositionTable = 'aa0001f4-5eed-4000-8000-0000000001f4'
                WHERE rowid = (SELECT max(rowid) FROM Sm2TiItem)"#,
            r#"INSERT INTO "ListMgt::LmVersion_ListMgt::LmVersionTable" SELECT DbOwner, 'another', 'Locals', 99
                FROM "ListMgt::LmVersion_ListMgt::LmVersionTable" ORDER BY rowid DESC LIMIT 1"#,
        ] {
            let at = |step: Step, _: &Path, conn: Option<&Connection>| {
                if let (Step::AfterApply, Some(c)) = (step, conn) {
                    assert_eq!(c.execute(sql, []).unwrap(), 1);
                }
                Ok(())
            };
            let Err(e) = fx.save(&payload, Hooks { at: Some(&at), ..Hooks::default() }) else { panic!("saved: {sql}") };
            assert!(e.message.contains("Self-check failed"), "{sql}: {}", e.message);
        }
        assert!(fx.save(&payload, Hooks::default()).is_ok());
    }
}
